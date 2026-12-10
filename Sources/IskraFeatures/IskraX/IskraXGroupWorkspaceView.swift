#if DEBUG || ISKRA_X_STANDALONE
#if !ISKRA_X_STANDALONE
import IskraCore
#endif
import IskraDesign
import SwiftUI

enum IskraXGroupWire {
    enum Failure: Error { case invalid, rejected }
    enum Profile: String, Decodable, Hashable { case native }

    struct Room: Decodable, Hashable, Identifiable {
        enum Status: String, Decodable, Hashable { case active, removed, conflict }
        let id: String
        let name: String
        let profile: Profile
        let epoch: UInt64
        let status: Status
        let memberCount: Int
        let direct: Direct?

        var needsDirectInvitation: Bool { status == .active && direct.map { !$0.hasPeer && !$0.blocked } == true }
    }

    struct Direct: Decodable, Hashable {
        let peer: String
        let receipts: Bool
        let blocked: Bool
        let peerMember: Bool?

        var hasPeer: Bool { peerMember == true }
    }

    struct Line: Decodable, Identifiable {
        typealias Reaction = IskraXNativeConversationClient.Snapshot.Line.Reaction
        enum Status: String, Decodable { case queued, sent, read, failed }

        let id: String
        let text: String?
        let timestampMs: Int64?
        let senderId: String
        let senderName: String?
        let outgoing: Bool
        let status: Status?
        let retryable: Bool?
        let edited: Bool
        let deleted: Bool
        let replyTo: String?
        let reactions: [Reaction]
        let attachment: Attachment?
        let threadRoot: String?
        let forward: Forward?
        let poll: PollInfo?

        var displayName: String { senderName ?? senderId }
        var hasContent: Bool { !deleted && (text != nil || attachment != nil || poll != nil) }
        var previewText: String? { text ?? poll?.question ?? attachment?.filename }

        var canForward: Bool {
            !deleted && (text != nil || attachment.map { $0.sticker != true && $0.filename != "voice.m4a" } == true)
        }

        func hasOwnReaction(_ emoji: String) -> Bool {
            reactions.contains { $0.selected && $0.emoji.utf8.elementsEqual(emoji.utf8) }
        }

        func message(quoted: Line?, disclosesRead: Bool = false, carriesReadMark: Bool = false) -> Message? {
            guard let timestampMs else { return nil }
            let delivery: DeliveryStatus?
            if outgoing && !deleted {
                delivery = switch status {
                case .queued: .sending
                case .sent: .sent
                case .read: disclosesRead ? .read : .sent
                case .failed: .failed(.server)
                case nil: nil
                }
            } else {
                delivery = nil
            }
            let preview = replyTo.map { target in
                if let quoted, quoted.id == target, !quoted.deleted, let text = quoted.previewText {
                    return ReplyPreview(eventID: target, senderName: quoted.displayName, senderID: quoted.senderId, text: text)
                }
                return ReplyPreview(eventID: target, senderName: nil, text: String(localized: CoreStrings.Reply.unavailable))
            }
            let kind: MessageKind = if deleted { .deleted }
            else if let poll = poll?.model { .poll(poll) }
            else { (text ?? attachment?.filename).map(MessageKind.text) ?? .unreadable }
            var message = Message(id: id, kind: kind,
                           senderID: senderId, senderName: displayName, senderAvatarURL: nil, isOwn: outgoing,
                           timestamp: Date(timeIntervalSince1970: Double(timestampMs) / 1_000), delivery: delivery,
                           isEdited: edited && !deleted, replyTo: deleted ? nil : preview, reactions: deleted ? [] :
                            reactions.map { MessageReaction(key: $0.emoji, count: $0.count, isMine: $0.selected) },
                           carriesReadMark: carriesReadMark)
            #if ISKRA_X_STANDALONE
            message.isForwarded = forward != nil
            #endif
            return message
        }
    }

    struct Forward: Decodable {
        let timestampMs: Int64?
    }

    struct PollInfo: Decodable {
        let question: String
        let answers: [String]
        let maxSelections: Int
        let undisclosed: Bool
        let ended: Bool
        let chosen: [Int]
        let voters: Int
        let counts: [Int]

        var model: Poll? {
            guard (2...20).contains(answers.count), counts.count == answers.count,
                  (1...answers.count).contains(maxSelections), voters >= 0,
                  counts.allSatisfy({ (0...voters).contains($0) }),
                  chosen.allSatisfy({ answers.indices.contains($0) }) else { return nil }
            let winner = ended ? counts.max() ?? 0 : 0
            return Poll(question: question, answers: answers.enumerated().map { index, text in
                Poll.Answer(id: String(index), text: text, votes: counts[index],
                            isChosen: chosen.contains(index), isWinner: winner > 0 && counts[index] == winner)
            }, maxSelections: maxSelections, isDisclosed: !undisclosed, isEnded: ended, voters: voters)
        }
    }

    struct PollInput: Encodable {
        let question: String
        let answers: [String]
        let maxSelections: Int
        let undisclosed: Bool

        init(_ draft: PollDraft) throws {
            question = draft.question.trimmingCharacters(in: .whitespacesAndNewlines)
            answers = draft.trimmedAnswers
            maxSelections = draft.isMultipleChoice ? answers.count : 1
            undisclosed = draft.isAnonymous
            guard draft.canSend, question.utf8.count <= 4096,
                  answers.allSatisfy({ $0.utf8.count <= 1024 }) else { throw Failure.invalid }
        }
    }

    struct Attachment: Decodable, Equatable {
        let filename: String
        let bytes: Int64
        let sticker: Bool?
    }

    struct RoomPreview: Decodable, Equatable {
        let text: String?
        let attachment: Attachment?
        let deleted: Bool
        let timestampMs: Int64?
        let status: Line.Status?
        let outgoing: Bool
    }

    struct Snapshot: Decodable {
        let published: Bool?
        let queued: Int?
        let relayDefaults: Bool?
        let manualRoutes: [Route]?
        let publicRooms: [PublicRoom]?
        let preview: RoomPreview?
        let capabilities: [String]?
        let room: Room?
        let rooms: [Room]?
        let messages: [Line]?
        let route: Route?
        let routes: [Route]?
        let transport: Transport?
        let contacts: [Contact]?
        let contact: Contact?
        let sync: SyncReport?
        let invite: PreparedInvite?
        let invites: [InviteHint]?
        let contactCard: ContactCard?
        let settingsRoom: String?
        let settingsSync: SettingsSyncReport?
        let draft: String?
        let shared: Bool?
        let members: [Member]?
        let canRemove: Bool?
        let allowStrangers: Bool?
        let revoked: Bool?
        let hits: [SearchHit]?
        let organization: IskraXGroupOrganization.Settings?
    }

    struct SearchHit: Decodable, Identifiable {
        let room: String
        let message: String
        let text: String
        var id: String { "\(room):\(message)" }
    }

    struct Route: Decodable, Equatable {
        let slot: Int?
        let relay: String
        let address: String?
        let tlsFingerprint: String?
        let builtin: Bool?
    }

    struct RouteInput: Encodable, Equatable {
        let relay: String
        let address: String?
        let caDer: String
    }

    struct Transport: Codable, Equatable {
        enum Mode: String, Codable { case direct, proxied = "private" }

        struct Proxy: Codable, Equatable {
            enum Kind: String, Codable { case socks5, httpConnect = "http_connect" }

            let kind: Kind
            let address: String
        }

        let mode: Mode
        let proxy: Proxy?

        static let direct = Self(mode: .direct, proxy: nil)
    }

    struct Contact: Decodable, Equatable, Identifiable {
        let account: String
        let device: String?
        let fingerprint: String
        let name: String?
        var id: String { device.map { "\(account):\($0)" } ?? account }
    }

    struct ContactCard: Decodable, Equatable {
        let descriptor: String
        let fingerprint: String
    }

    struct PreparedInvite: Decodable, Equatable {
        let id: String
        let descriptor: String
        let fingerprint: String
    }

    struct InviteHint: Decodable, Equatable, Identifiable {
        let id: String
        let account: String
        let device: String?
        let room: String
        let epoch: UInt64
    }

    struct InviteContact: Encodable {
        let account: String
        let device: String
    }

    struct Member: Decodable, Equatable, Identifiable {
        let account: String
        let device: String
        let local: Bool
        let owner: Bool

        var id: String { "\(account):\(device)" }

        var hasValidIdentity: Bool {
            [account, device].allSatisfy { identifier in
                identifier.utf8.count == 64 && identifier.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
            }
        }
    }

    struct Roster {
        let members: [Member]
        private let canRemove: Bool

        init(_ snapshot: Snapshot) throws {
            guard let members = snapshot.members, let canRemove = snapshot.canRemove,
                  members.allSatisfy(\.hasValidIdentity), Set(members.map(\.id)).count == members.count,
                  members.count(where: \.local) == 1, members.first(where: \.local)?.owner == canRemove else {
                throw Failure.invalid
            }
            self.members = members
            self.canRemove = canRemove
        }

        func mayRemove(_ member: Member) -> Bool {
            canRemove && !member.local && members.contains(member)
        }
    }

    enum MessageChange: Encodable {
        case edit(String)
        case delete
        case reaction(emoji: String, present: Bool)

        private enum CodingKeys: String, CodingKey { case kind, text, emoji, present }

        func encode(to encoder: Encoder) throws {
            var container = encoder.container(keyedBy: CodingKeys.self)
            switch self {
            case let .edit(text):
                try container.encode("edit", forKey: .kind)
                try container.encode(text, forKey: .text)
            case .delete:
                try container.encode("delete", forKey: .kind)
            case let .reaction(emoji, present):
                try container.encode("reaction", forKey: .kind)
                try container.encode(emoji, forKey: .emoji)
                try container.encode(present, forKey: .present)
            }
        }

        func isApplied(to line: Line) -> Bool {
            switch self {
            case let .edit(text): line.text?.utf8.elementsEqual(text.utf8) == true && !line.deleted
            case .delete: line.deleted
            case let .reaction(emoji, present): !line.deleted && line.hasOwnReaction(emoji) == present
            }
        }

        func isAuthorized(for line: Line) -> Bool {
            switch self {
            case .edit: line.outgoing && !line.deleted && line.text != nil && line.attachment == nil
            case .delete: line.outgoing && (line.deleted || line.hasContent)
            case .reaction: line.hasContent
            }
        }

        static func acceptsEmoji(_ emoji: String) -> Bool {
            guard emoji.utf8.count <= 128, emoji.count == 1, let first = emoji.unicodeScalars.first,
                  first.properties.isEmoji, !first.properties.isEmojiModifier,
                  !emoji.unicodeScalars.contains(where: { $0.properties.isWhitespace || $0.properties.generalCategory == .control })
            else { return false }
            if first.isASCII {
                let suffix = emoji.unicodeScalars.dropFirst().map(\.value)
                return suffix == [0x20e3] || suffix == [0xfe0f, 0x20e3]
            }
            if (0x1f1e6...0x1f1ff).contains(first.value) {
                return emoji.unicodeScalars.count == 2 && emoji.unicodeScalars.allSatisfy { (0x1f1e6...0x1f1ff).contains($0.value) }
            }
            return emoji.unicodeScalars.last?.value != 0x200d
        }
    }

    struct SyncReport: Decodable, Equatable {
        enum Status: String, Decodable {
            case synchronized
            case waitingForRelay = "waiting_for_relay"
            case waitingForContact = "waiting_for_contact"
            case routeRequired = "route_required"
        }

        let published: Int
        let received: Int
        let queued: Int
        let status: Status

        var heading: String {
            switch status {
            case .synchronized: IskraXGroupStrings.text("Group synchronized")
            case .waitingForRelay: IskraXGroupStrings.text("Waiting for the relay")
            case .waitingForContact: IskraXGroupStrings.text("Waiting for contact verification")
            case .routeRequired: IskraXGroupStrings.text("Set up a relay to synchronize")
            }
        }
    }

    struct SettingsSyncReport: Decodable, Equatable {
        let status: SyncReport.Status
        let published: Int
        let received: Int

        var heading: String {
            if status == .synchronized { return IskraXGroupStrings.text("Drafts synchronized") }
            return SyncReport(published: published, received: received, queued: 0, status: status).heading
        }
    }

    private struct Reply: Decodable {
        let version: Int
        let data: Snapshot?
        let error: String?
    }

    struct PublicRoom: Decodable, Identifiable {
        let id: String
        let name: String
        let publisher: String
    }

    struct Request: Encodable {
        let command: String
        var name: String?
        var picture: String?
        var room: String?
        var nonce: String?
        var text: String?
        var replyTo: String?
        var route: RouteInput?
        var slot: Int?
        var transport: Transport?
        var descriptor: String?
        var expectedFingerprint: String?
        var witness: String?
        var id: String?
        var eventId: String?
        var change: MessageChange?
        var organizationChange: IskraXGroupOrganization.Change?
        var account: String?
        var device: String?
        var contacts: [InviteContact]?
        var enabled: Bool?
        var blocked: Bool?
        var operation: String?
        var allowed: Bool?
        var query: String?
        var listed: Bool?
        var sourceRoom: String?
        var threadRoot: String?
        var poll: PollInput?
        var choices: [Int]?
    }

    static func send(_ request: Request, via client: IskraXAccountClient, includesAttachment: Bool = false) async throws -> Snapshot {
        let encoder = JSONEncoder()
        encoder.keyEncodingStrategy = .convertToSnakeCase
        var body = try encoder.encode(request)
        defer { body.resetBytes(in: 0..<body.count) }
        guard body.count <= 128 * 1024 else { throw Failure.invalid }
        var response = if includesAttachment {
            try await client.stageGroupAttachment(body)
        } else {
            try await client.requestGroupWorkspace(body)
        }
        defer { response.resetBytes(in: 0..<response.count) }
        return try decode(response)
    }

    static func decode(_ data: Data) throws -> Snapshot {
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        let reply = try decoder.decode(Reply.self, from: data)
        guard reply.version == 1 else { throw Failure.invalid }
        if reply.error != nil { throw Failure.rejected }
        guard let snapshot = reply.data else { throw Failure.invalid }
        return snapshot
    }
}

enum IskraXGroupStrings {
    static func text(_ key: String.LocalizationValue) -> String {
        String(localized: key, table: "IskraXChats", bundle: .module)
    }

    static func resource(_ key: String.LocalizationValue) -> LocalizedStringResource {
        LocalizedStringResource(key, table: "IskraXChats", bundle: .atURL(Bundle.module.bundleURL))
    }
}

struct IskraXGroupPresentation {
    typealias Wire = IskraXGroupWire

    let room: Wire.Room
    let lines: [Wire.Line]
    var capabilities: Set<String> = []
    var pending: Int?

    var canCompose: Bool {
        room.status == .active && (room.direct.map { $0.hasPeer && !$0.blocked } ?? true)
    }

    var disclosesRead: Bool {
        canCompose && capabilities.contains("native_direct") && room.direct?.receipts == true
    }

    func canSendReadReceipt(for line: Wire.Line) -> Bool {
        disclosesRead && !line.outgoing && !line.deleted && line.text != nil && line.senderId == room.direct?.peer
    }

    var lastReadReceipt: String? {
        guard disclosesRead else { return nil }
        return lines.last { $0.outgoing && $0.status == .read && $0.hasContent }?.id
    }

    var canChangeMessages: Bool { canCompose && capabilities.contains("group_message_actions") }

    func canReact(to line: Wire.Line) -> Bool {
        canChangeMessages && line.hasContent
    }

    func canEditOrDelete(_ line: Wire.Line) -> Bool {
        canReact(to: line) && line.outgoing
    }

    func visibleAttachment(for line: Wire.Line) -> Wire.Attachment? {
        guard !line.deleted, capabilities.contains("native_attachments") else { return nil }
        return line.attachment
    }

    var queuedCount: Int {
        pending ?? lines.count { $0.outgoing && !$0.deleted && $0.status == .queued }
    }

    var deliveryNotice: String {
        switch room.status {
        case .active:
            if room.direct?.blocked == true {
                IskraXGroupStrings.text("Contact blocked. Sending and synchronization are paused.")
            } else if room.needsDirectInvitation {
                IskraXGroupStrings.text("Invite a verified device to start this chat.")
            } else if capabilities.contains("group_delivery") {
                IskraXGroupStrings.text("Queued messages are sent during synchronization.")
            } else {
                IskraXGroupStrings.text("Messages stay queued until group delivery is available.")
            }
        case .removed: IskraXGroupStrings.text("This device was removed from the group.")
        case .conflict: IskraXGroupStrings.text("Group state needs reconciliation.")
        }
    }

    static func read(room id: String, via account: IskraXAccountClient) async throws -> Self {
        let list = try await Wire.send(.init(command: "list"), via: account)
        guard list.capabilities?.contains("native_groups") == true, let room = list.rooms?.first(where: { $0.id == id }) else {
            throw Wire.Failure.invalid
        }
        let timeline = try await Wire.send(.init(command: "timeline", room: id), via: account)
        guard let lines = timeline.messages else { throw Wire.Failure.invalid }
        return Self(room: room, lines: lines, capabilities: Set(list.capabilities ?? []), pending: timeline.queued)
    }
}

struct IskraXGroupWorkspaceView: View {
    typealias Wire = IskraXGroupWire

    struct SettingsContext {
        let capabilities: Set<String>
        let drafts: IskraXGroupDrafts
        let organization: IskraXGroupOrganization
        let rooms: [Wire.Room]
    }

    private struct DirectSetup: Identifiable {
        let room: Wire.Room?
        var id: String { room?.id ?? "new-direct" }
    }

    let account: IskraXAccountClient
    let profileName: String?
    let profilePhoto: Data?
    let onSettings: ((SettingsContext) -> Void)?
    @State private var compactColumn: NavigationSplitViewColumn = .sidebar
    @Environment(\.chatPeek) private var chatPeek
    #if os(iOS)
    @Environment(\.horizontalSizeClass) private var horizontalSizeClass
    #endif
    @State private var drafts: IskraXGroupDrafts
    @State private var organization: IskraXGroupOrganization

    @State private var rooms: [Wire.Room] = []
    #if ISKRA_X_STANDALONE
    @State private var roomPreviews: [String: Wire.RoomPreview] = [:]
    @State private var previewGeneration = 0
    @State private var choosingRoomFolder: Wire.Room?
    #endif
    @State private var selected: Wire.Room?
    @State private var favoriteFocus: String?
    @State private var archived = false
    @State private var folder: String?
    @State private var organizationPage: IskraXGroupOrganizationPage?
    @State private var directSetup: DirectSetup?
    @State private var directToOpen: Wire.Room?
    @State private var opened = false
    @State private var busy = false
    @State private var failed = false
    @State private var showingNewChat = false
    @State private var showingCreate = false
    @State private var groupCreationFailed = false
    @State private var peopleQuery = ""
    @State private var createdRoom: Wire.Room?
    @FocusState private var groupNameFocused: Bool
    @State private var showingDeliverySettings = false
    @State private var searchText = ""
    @State private var searchHits: [Wire.SearchHit] = []
    @State private var searchFailed = false
    @State private var searching = false
    @State private var openingSearchHit = false
    @State private var capabilities: Set<String> = []
    @State private var name = ""
    @State private var closing: Task<Void, Never>?

    init(account: IskraXAccountClient, profileName: String? = nil, profilePhoto: Data? = nil,
         onSettings: ((SettingsContext) -> Void)? = nil) {
        self.account = account
        self.profileName = profileName
        self.profilePhoto = profilePhoto
        self.onSettings = onSettings
        _drafts = State(initialValue: IskraXGroupDrafts(account: account))
        _organization = State(initialValue: IskraXGroupOrganization(account: account))
    }

    var body: some View {
        Group {
            if onSettings != nil {
                NavigationSplitView(preferredCompactColumn: $compactColumn) {
                    roomList
                        #if os(macOS)
                        .navigationSplitViewColumnWidth(Theme.Size.sideColumn)
                        .frame(minHeight: Theme.Size.columnMinimumHeight)
                        #else
                        .navigationSplitViewColumnWidth(min: Theme.Size.sidebarMinimum,
                                                        ideal: Theme.Size.sidebarIdeal,
                                                        max: Theme.Size.sidebarMaximum)
                        #endif
                } detail: {
                    NavigationStack {
                        if let selected { conversation(selected) }
                        else {
                            BlinkingSpark()
                                #if os(macOS)
                                .frame(minWidth: Theme.Size.windowMinimum - Theme.Size.sideColumn)
                                #endif
                                .frame(maxWidth: .infinity, maxHeight: .infinity)
                        }
                    }
                }
            } else {
                roomList.navigationDestination(item: $selected) { conversation($0) }
            }
        }
        .task { await load() }
        .refreshable { await load() }
        .onDisappear {
            if onSettings == nil && selected == nil {
                opened = false
                closing = Task {
                    await drafts.flushAll()
                    await account.closeGroupWorkspace()
                }
            }
        }
        .pageSheet(isPresented: $showingDeliverySettings, onDismiss: { Task { await load() } }) {
            IskraXGroupDeliverySettingsView(account: account, capabilities: capabilities, drafts: drafts)
        }
        .pageSheet(item: $organizationPage, onDismiss: { Task { await refreshOrganization() } }) { page in
            IskraXGroupOrganizationView(page: page, organization: organization, rooms: rooms, openFavorite: openFavorite)
        }
        #if ISKRA_X_STANDALONE
        .pageSheet(item: $choosingRoomFolder) { room in
            roomFolderMembership(room)
        }
        #endif
        .pageSheet(item: $directSetup, onDismiss: finishDirectSetup) { setup in
            NavigationStack {
                IskraXGroupInviteContactView(account: account, room: setup.room, startsDirect: true,
                                             onOpenDirect: { room in
                    directToOpen = room
                    directSetup = nil
                }, onInvite: { room, _ in
                    if let index = rooms.firstIndex(where: { $0.id == room.id }) { rooms[index] = room }
                    else { rooms.insert(room, at: 0) }
                })
                .toolbar {
                    ToolbarItem(placement: .cancellationAction) {
                        Button(String(app: Strings.Folders.done)) { directSetup = nil }
                    }
                }
            }
        }
        .pageSheet(isPresented: $showingNewChat, onDismiss: finishNewChat) {
            newChat
        }
        .alert(String(app: Strings.Problem.title), isPresented: $failed) {
            Button(String(app: Strings.Room.tryAgain)) { Task { await load() } }
            Button(String(app: Strings.Folders.cancel), role: .cancel) {}
        }
        .alert(String(app: Strings.Problem.title), isPresented: Binding(get: { organization.failed && selected == nil && organizationPage == nil }, set: {
            if !$0 { organization.failed = false }
        })) {
            Button(String(app: Strings.Room.tryAgain)) { Task { await refreshOrganization() } }
            Button(String(app: Strings.Folders.cancel), role: .cancel) {}
        }
    }

    private var roomList: some View {
        List(selection: sidebarSelection) {
            if hasSearch {
                searchRows
            } else {
                if archived || organization.settings?.archivedRooms.isEmpty == false { archiveEntry }
                ForEach(Array(visibleRooms.enumerated()), id: \.element.id) { index, room in
                    roomRow(room)
                        .tag(room.id)
                        .separatorsBetweenRowsOnly(isFirst: index == 0, isLast: index == visibleRooms.count - 1)
                }
            }
        }
        .roomListStyle(nativeSidebar: usesSidebarStyle)
        .navigationTitle(archived ? Text(IskraXGroupStrings.text("Archive")) : Text(Strings.RoomList.title))
        .toolbarTitleDisplayMode(.inline)
        .toolbar(removing: .sidebarToggle)
        .toolbar {
            if sidebarChrome {
                ToolbarItem(placement: .primaryAction) { newChatButton.disabled(!opened || busy) }
                toolbarGlassGap(placement: .primaryAction, flexible: true)
                ToolbarItem(placement: .primaryAction) { settingsButton }
            } else {
                ToolbarItem(placement: .navigation) { newChatButton.disabled(!opened || busy) }
                if let profileName, onSettings != nil {
                    ToolbarItem(placement: .primaryAction) {
                        NavigationPortraitButton(title: Text(Strings.Account.settings), action: openSettings) {
                            #if ISKRA_X_STANDALONE
                            IskraXAvatar(name: profileName, size: Theme.Size.avatarToolbar, picture: profilePhoto)
                            #else
                            Avatar(name: profileName, url: nil, size: Theme.Size.avatarToolbar, seed: profileName)
                            #endif
                        }
                    }
                    .outsideToolbarGlass()
                } else {
                    ToolbarItem(placement: .primaryAction) { settingsButton }
                }
            }
            if organization.shared {
                ToolbarItem(placement: .primaryAction) { organizationMenu }
            }
        }
        .modifier(SearchField(usesSidebar: usesSidebarStyle, available: capabilities.contains("group_search"), query: $searchText))
        .safeAreaInset(edge: .top) {
            if !hasSearch, !archived, organization.shared,
               let settings = organization.settings, !settings.folders.isEmpty {
                folderTabs(settings)
            }
        }
        .scrollDismissesKeyboard(.immediately)
        .overlay {
            if busy && !opened { ProgressView() }
            else if searchFailed && hasSearch {
                Text(IskraXGroupStrings.text("Could not search this device")).foregroundStyle(.secondary)
            } else if hasSearch && !searching && searchHits.isEmpty {
                ContentUnavailableView.search(text: searchText)
            } else if opened && !hasSearch && visibleRooms.isEmpty && !archived && folder == nil {
                EmptyChatList()
            }
        }
        .task(id: searchText) { await lookup(searchText) }
    }

    private struct SearchField: ViewModifier {
        let usesSidebar: Bool
        let available: Bool
        @Binding var query: String

        func body(content: Content) -> some View {
            if available && usesSidebar {
                content.searchable(text: $query, placement: .sidebar, prompt: Text(Strings.RoomList.searchPrompt))
            } else if available {
                content.safeAreaInset(edge: .bottom) { RoomSearchField(text: $query) }
            } else {
                content
            }
        }
    }

    private var sidebarChrome: Bool {
        #if os(macOS)
        true
        #else
        UIDevice.current.userInterfaceIdiom != .phone && horizontalSizeClass == .regular
        #endif
    }

    private var usesSidebarStyle: Bool {
        #if os(macOS)
        onSettings != nil
        #else
        false
        #endif
    }

    private var sidebarSelection: Binding<String?>? {
        guard sidebarChrome else { return nil }
        return Binding(get: { selected?.id }, set: { id in
            guard let room = rooms.first(where: { $0.id == id }), !room.needsDirectInvitation else { return }
            favoriteFocus = nil
            selectRoom(room)
        })
    }

    private func folderTabs(_ settings: IskraXGroupOrganization.Settings) -> some View {
        let all = FolderTabStrip.Tab(id: "", title: IskraXGroupStrings.text(supportsDirect ? "All chats" : "All groups"),
                                     unread: settings.visibleRooms(rooms, archived: false, folder: nil)
                                        .filter { settings.unreadRooms.contains($0.id) }.count)
        let tabs = settings.folders.map { folder in
            FolderTabStrip.Tab(id: folder.id, title: folder.name,
                               unread: settings.visibleRooms(rooms, archived: false, folder: folder.id)
                                .filter { settings.unreadRooms.contains($0.id) }.count)
        }
        return FolderTabStrip(tabs: [all] + tabs,
                              selection: Binding(get: { folder ?? "" }, set: { folder = $0.isEmpty ? nil : $0 }),
                              title: Text(IskraXGroupStrings.text("Folders")), onEdit: { organizationPage = .folders })
    }

    private var settingsButton: some View {
        Button(action: openSettings) { Image(systemName: "gearshape").font(.body.weight(.medium)) }
        .accessibilityLabel(Text(Strings.Account.settings))
        .disabled(onSettings == nil && !opened)
    }

    private func openSettings() {
        if let onSettings {
            onSettings(SettingsContext(capabilities: capabilities, drafts: drafts, organization: organization, rooms: rooms))
        } else {
            showingDeliverySettings = true
        }
    }

    private func conversation(_ room: Wire.Room) -> some View {
        IskraXGroupConversation(account: account, room: room, drafts: drafts, organization: organization, focus: favoriteFocus,
                                onPreview: { preview in
            #if ISKRA_X_STANDALONE
            roomPreviews[room.id] = preview
            #endif
        }) {
            rooms.removeAll { $0.id == room.id }
            selected = nil
            compactColumn = .sidebar
            Task { await load() }
        }
        .id(room.id)
        #if os(macOS)
        .frame(minWidth: Theme.Size.windowMinimum - Theme.Size.sideColumn)
        #endif
    }

    private func selectRoom(_ room: Wire.Room) {
        selected = room
        compactColumn = .detail
    }

    private var supportsDirect: Bool { capabilities.contains("native_direct") }

    private var newChatButton: some View {
        Button {
            peopleQuery = ""
            showingCreate = false
            showingNewChat = true
        } label: {
            Image(systemName: "plus").font(.body.weight(.medium))
        }
        .accessibilityLabel(Text(Strings.RoomList.newConversation))
    }

    private var newChat: some View {
        NavigationStack {
            List {
                if peopleQuery.isEmpty {
                    Section {
                        if supportsDirect {
                            NavigationLink {
                                IskraXGroupInviteContactView(account: account, room: nil, startsDirect: true,
                                                             onOpenDirect: openFromNewChat, onInvite: { room, _ in
                                    if let index = rooms.firstIndex(where: { $0.id == room.id }) { rooms[index] = room }
                                    else { rooms.insert(room, at: 0) }
                                })
                            } label: {
                                NewChatActionRow(title: Text(IskraXGroupStrings.text("New direct chat")), systemImage: "person")
                            }
                        }
                        Button {
                            name = ""
                            showingCreate = true
                        } label: {
                            NewChatActionRow(title: Text(Strings.RoomList.New.createRoom), systemImage: "person.3")
                        }
                        #if ISKRA_X_STANDALONE
                        if capabilities.contains("public_room_directory") {
                            NavigationLink {
                                IskraXPublicRooms(account: account)
                            } label: {
                                NewChatActionRow(title: Text(Strings.RoomList.New.publicRooms), systemImage: "globe")
                            }
                        }
                        #endif
                    }
                }
                let contacts = rooms.filter { room in
                    room.status == .active && room.direct?.hasPeer == true && room.direct?.blocked == false &&
                    (peopleQuery.isEmpty || room.name.localizedCaseInsensitiveContains(peopleQuery))
                }
                if !contacts.isEmpty {
                    Section {
                        ForEach(contacts.sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }) { room in
                            Button { openFromNewChat(room) } label: { Text(room.name) }
                        }
                    } header: {
                        Text(Strings.RoomList.New.yourChats)
                    }
                } else if !peopleQuery.isEmpty {
                    Text(Strings.RoomList.New.nobodyFound).foregroundStyle(.secondary)
                }
            }
            .listStyle(.plain)
            #if os(iOS)
            .searchable(text: $peopleQuery, placement: .navigationBarDrawer(displayMode: .always),
                        prompt: Text(Strings.RoomList.New.searchPrompt))
            #else
            .safeAreaInset(edge: .top, spacing: 0) {
                VStack(spacing: Theme.Spacing.normal) {
                    Text(Strings.RoomList.newChat).font(.headline).accessibilityAddTraits(.isHeader)
                    SheetSearchField(text: $peopleQuery, prompt: Strings.RoomList.New.searchPrompt)
                }
                .padding(Theme.Spacing.roomy)
            }
            .toolbar(removing: .title)
            #endif
            .autocorrectionDisabled()
            .scrollDismissesKeyboard(.immediately)
            .navigationTitle(Text(Strings.RoomList.newChat))
            .toolbarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(String(app: Strings.Folders.cancel)) { showingNewChat = false }
                        .disabled(busy)
                }
            }
            .navigationDestination(isPresented: $showingCreate) { newGroup }
        }
        #if os(macOS)
        .frame(minWidth: Theme.Size.listSheetWidth, minHeight: Theme.Size.listSheetHeight)
        #endif
    }

    private var newGroup: some View {
        Form {
            Section {
                TextField(String(app: Strings.Room.Manage.namePlaceholder), text: $name)
                    .focused($groupNameFocused)
                    .onSubmit { Task { await create() } }
            } footer: {
                Label(Strings.RoomList.New.willBeEncrypted, systemImage: "lock.fill")
            }
        }
        .formStyle(.groupedRows)
        .navigationTitle(Text(Strings.RoomList.newRoom))
        .toolbarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .confirmationAction) {
                if busy { ProgressView() }
                else {
                    Button(String(app: Strings.RoomList.New.create)) { Task { await create() } }
                        .disabled(name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                }
            }
        }
        .disabled(busy)
        .interactiveDismissDisabled(busy)
        .onAppear { groupNameFocused = true }
        .alert(String(app: Strings.Problem.title), isPresented: $groupCreationFailed) {
            Button(String(app: Strings.Room.tryAgain)) { Task { await create() } }
            Button(String(app: Strings.Folders.cancel), role: .cancel) {}
        }
    }

    private func openFromNewChat(_ room: Wire.Room) {
        createdRoom = room
        showingNewChat = false
    }

    private func finishNewChat() {
        guard let room = createdRoom else { return }
        createdRoom = nil
        archived = organization.settings?.archivedRooms.contains(room.id) == true
        folder = nil
        favoriteFocus = nil
        selectRoom(room)
    }

    private func finishDirectSetup() {
        if let room = directToOpen, room.direct?.hasPeer == true, room.direct?.blocked == false {
            archived = organization.settings?.archivedRooms.contains(room.id) == true
            folder = nil
            favoriteFocus = nil
            selectRoom(room)
        } else {
            Task { await load() }
        }
        directToOpen = nil
    }

    private var visibleRooms: [Wire.Room] {
        organization.settings?.visibleRooms(rooms, archived: archived, folder: archived ? nil : folder) ?? (archived ? [] : rooms)
    }

    private var archiveEntry: some View {
        Button { archived.toggle() } label: {
            Label(IskraXGroupStrings.text(archived ? (supportsDirect ? "All chats" : "All groups") : "Archive"),
                  systemImage: archived ? "chevron.backward" : "archivebox")
                .font(.subheadline.weight(.medium))
                .foregroundStyle(.secondary)
                .frame(maxWidth: .infinity, alignment: .leading)
                .contentShape(.rect)
        }
        .buttonStyle(.plain)
        .listRowSeparator(.hidden, edges: .top)
    }

    private var organizationMenu: some View {
        Menu {
            if organization.shared {
                Button { organizationPage = .favorites } label: { Label(IskraXGroupStrings.text("Saved messages"), systemImage: "star") }
                Button { organizationPage = .folders } label: { Label(IskraXGroupStrings.text("Folders"), systemImage: "folder") }
            } else {
                Text(IskraXGroupStrings.text("Open an empty group’s details to enable settings sync."))
            }
        } label: {
            Image(systemName: "ellipsis.circle").accessibilityLabel(IskraXGroupStrings.text("Group organization"))
        }
        .disabled(!opened || busy || organization.busy)
    }

    private func roomRow(_ room: Wire.Room) -> some View {
        let settings = organization.settings
        let pinned = settings?.pinnedRooms.contains(room.id) == true
        let unread = settings?.unreadRooms.contains(room.id) == true
        return Button {
            guard chatPeek?.isPeeking(at: room.id) != true else { return }
            if room.needsDirectInvitation {
                directSetup = DirectSetup(room: room)
                return
            }
            favoriteFocus = nil
            selectRoom(room)
        } label: {
            #if ISKRA_X_STANDALONE
            RoomRow(room: RoomSummary(id: room.id, name: room.name, kind: room.direct == nil ? .group : .direct, privacy: .protected),
                    compact: sidebarChrome, preview: roomPreviews[room.id], draft: drafts.rooms[room.id]?.text,
                    pinned: pinned, unread: unread, blocked: room.direct?.blocked == true,
                    needsInvitation: room.needsDirectInvitation)
            #else
            HStack(spacing: Theme.Spacing.close) {
                RoomRow(room: RoomSummary(id: room.id, name: room.name, kind: room.direct == nil ? .group : .direct, privacy: .protected),
                        compact: sidebarChrome)
                if room.needsDirectInvitation {
                    Image(systemName: "person.badge.plus").font(.caption).foregroundStyle(.secondary)
                        .accessibilityLabel(IskraXGroupStrings.text("Invite a verified device"))
                }
                if room.direct?.blocked == true {
                    Image(systemName: "person.crop.circle.badge.xmark").font(.caption).foregroundStyle(.secondary)
                        .accessibilityLabel(IskraXGroupStrings.text("Contact blocked"))
                }
                if pinned {
                    Image(systemName: "pin.fill").font(.caption).foregroundStyle(.secondary)
                        .accessibilityLabel(IskraXGroupStrings.text("Pinned group"))
                }
                if unread {
                    Circle().fill(Color.accentColor).frame(width: 8, height: 8)
                        .accessibilityLabel(IskraXGroupStrings.text("Unread"))
                }
            }
            #endif
        }
        .buttonStyle(.plain)
        #if ISKRA_X_STANDALONE
        .task(id: previewGeneration) { await loadRoomPreview(room.id) }
        .modifier(IskraXChatPeekGesture(enabled: room.status == .active && !room.needsDirectInvitation) { openPeek(room) })
        .swipeActions(edge: .leading) {
            if organization.shared, room.status == .active {
                Button { Task { await organization.apply(.manualUnread(room: room.id, unread: !unread)) } } label: {
                    Label(unread ? Strings.RoomList.Peek.markRead : Strings.RoomList.Peek.markUnread,
                          systemImage: unread ? "envelope.open" : "envelope.badge")
                }
                .tint(.blue)
                Button { Task { await organization.apply(.pin(room: room.id, pinned: !pinned)) } } label: {
                    Label(pinned ? Strings.RoomList.Swipe.unpin : Strings.RoomList.Swipe.pin,
                          systemImage: pinned ? "pin.slash" : "pin")
                }
                .tint(.orange)
            }
        }
        .swipeActions(edge: .trailing) {
            if organization.shared, room.status == .active {
                let isArchived = settings?.archivedRooms.contains(room.id) == true
                Button { Task { await organization.apply(.archive(room: room.id, archived: !isArchived)) } } label: {
                    Label(isArchived ? Strings.RoomList.Swipe.unarchive : Strings.RoomList.Swipe.archive,
                          systemImage: isArchived ? "tray.and.arrow.up" : "archivebox")
                }
                .tint(.gray)
            }
        }
        #endif
        #if !ISKRA_X_STANDALONE || os(macOS)
        .contextMenu {
            #if ISKRA_X_STANDALONE && os(macOS)
            if room.status == .active && !room.needsDirectInvitation {
                Button { openPeek(room) } label: { Label(Strings.RoomList.Peek.peek, systemImage: "eye") }
            }
            #endif
            if organization.shared, let settings, room.status == .active {
                let isArchived = settings.archivedRooms.contains(room.id)
                Button {
                    Task { await organization.apply(.archive(room: room.id, archived: !isArchived)) }
                } label: {
                    Label(IskraXGroupStrings.text(isArchived ? "Move out of archive" : "Archive group"), systemImage: "archivebox")
                }
                Button {
                    Task { await organization.apply(.pin(room: room.id, pinned: !pinned)) }
                } label: {
                    Label(IskraXGroupStrings.text(pinned ? "Unpin group" : "Pin group"), systemImage: pinned ? "pin.slash" : "pin")
                }
                Button {
                    Task { await organization.apply(.manualUnread(room: room.id, unread: !unread)) }
                } label: {
                    Label(IskraXGroupStrings.text(unread ? "Mark as read" : "Mark as unread"),
                          systemImage: unread ? "envelope.open" : "envelope.badge")
                }
                if !settings.folders.isEmpty {
                    Menu(IskraXGroupStrings.text("Folders")) {
                        ForEach(settings.folders) { folder in
                            let included = folder.rooms.contains(room.id)
                            Button {
                                Task { await organization.apply(.folderRoom(folder: folder.id, room: room.id, present: !included)) }
                            } label: {
                                if included { Label(folder.name, systemImage: "checkmark") } else { Text(folder.name) }
                            }
                        }
                    }
                }
            }
        }
        #endif
    }

    #if ISKRA_X_STANDALONE
    private func roomFolderMembership(_ room: Wire.Room) -> some View {
        NavigationStack {
            Form {
                Section {
                    ForEach(organization.settings?.folders ?? []) { folder in
                        let included = folder.rooms.contains(room.id)
                        Button {
                            Task { await organization.apply(.folderRoom(folder: folder.id, room: room.id, present: !included)) }
                        } label: {
                            HStack {
                                Label(folder.name, systemImage: "folder")
                                Spacer()
                                SelectionMark(isOn: included)
                            }
                            .contentShape(.rect)
                        }
                        .buttonStyle(.plain)
                        .disabled(organization.busy)
                    }
                }
            }
            .formStyle(.groupedRows)
            .navigationTitle(room.name)
            .toolbarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button(String(app: Strings.Folders.done)) { choosingRoomFolder = nil }
                }
            }
        }
        .presentationDetents([.medium, .large])
    }

    private func loadRoomPreview(_ id: String) async {
        guard capabilities.contains("group_room_preview"),
              let reply = try? await Wire.send(.init(command: "preview", room: id), via: account),
              !Task.isCancelled, rooms.contains(where: { $0.id == id }), selected?.id != id else { return }
        roomPreviews[id] = reply.preview
    }

    private func openPeek(_ room: Wire.Room) {
        guard room.status == .active, !room.needsDirectInvitation, let chatPeek else { return }
        let open = { favoriteFocus = nil; selectRoom(room) }
        let settings = organization.settings
        let unread = settings?.unreadRooms.contains(room.id) == true
        var actions = [
            MessageMenuAction(title: Strings.RoomList.Peek.open, systemImage: "arrow.up.forward.app", perform: open)
        ]
        if organization.shared, let settings {
            let pinned = settings.pinnedRooms.contains(room.id)
            let archived = settings.archivedRooms.contains(room.id)
            actions += [
                .init(title: unread ? Strings.RoomList.Peek.markRead : Strings.RoomList.Peek.markUnread,
                      systemImage: unread ? "envelope.open" : "envelope.badge",
                      perform: { Task { await organization.apply(.manualUnread(room: room.id, unread: !unread)) } }),
                .init(title: pinned ? Strings.RoomList.Swipe.unpin : Strings.RoomList.Swipe.pin,
                      systemImage: pinned ? "pin.slash" : "pin",
                      perform: { Task { await organization.apply(.pin(room: room.id, pinned: !pinned)) } }),
                .init(title: archived ? Strings.RoomList.Swipe.unarchive : Strings.RoomList.Swipe.archive,
                      systemImage: archived ? "tray.and.arrow.up" : "archivebox",
                      perform: { Task { await organization.apply(.archive(room: room.id, archived: !archived)) } })
            ]
            if !settings.folders.isEmpty {
                actions.append(.init(title: Strings.Folders.addToFolder, systemImage: "folder.badge.plus",
                                     perform: { choosingRoomFolder = room }))
            }
        }
        chatPeek.present(ChatPeekPresentation(
            id: room.id, name: room.name, hasUnread: unread,
            avatar: AnyView(IskraXAvatar(name: room.name, size: Theme.Size.avatarToolbar)),
            conversation: AnyView(IskraXChatPeekTimeline(account: account, room: room)),
            actions: actions, onOpen: open
        ))
    }
    #endif

    private func refreshOrganization() async {
        guard capabilities.contains("group_organization") else {
            organization.clear()
            return
        }
        await organization.refresh()
        if let folder, organization.settings?.folders.contains(where: { $0.id == folder }) != true { self.folder = nil }
    }

    private func openFavorite(_ favorite: IskraXGroupOrganization.Settings.Favorite) {
        guard let room = rooms.first(where: { $0.id == favorite.room && $0.status == .active && !$0.needsDirectInvitation }),
              organization.settings?.includes(favorite.message, in: room.id) == true else { return }
        Task {
            do {
                let fresh = try await Wire.send(.init(command: "timeline", room: room.id), via: account)
                guard organizationPage == .favorites else { return }
                guard fresh.messages?.contains(where: { $0.id == favorite.message && $0.text != nil && !$0.deleted }) == true,
                      let settings = organization.settings, settings.includes(favorite.message, in: room.id) else {
                    await refreshOrganization()
                    return
                }
                organizationPage = nil
                archived = settings.archivedRooms.contains(room.id)
                folder = nil
                favoriteFocus = favorite.message
                selectRoom(room)
            } catch is CancellationError {
            } catch { organization.failed = true }
        }
    }

    private func load() async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        do {
            await closing?.value
            closing = nil
            if !opened { try await account.openGroupWorkspace() }
            let reply = try await Wire.send(.init(command: "list"), via: account)
            guard !Task.isCancelled, reply.capabilities?.contains("native_groups") == true, let rooms = reply.rooms else {
                throw Wire.Failure.invalid
            }
            self.rooms = rooms
            capabilities = Set(reply.capabilities ?? [])
            #if ISKRA_X_STANDALONE
            if !opened, capabilities.contains("group_default_relays") {
                _ = try await Wire.send(.init(command: "configure_default_relays"), via: account)
            }

            roomPreviews = roomPreviews.filter { key, _ in rooms.contains { $0.id == key } }
            previewGeneration += 1
            #endif
            opened = true
            await refreshOrganization()
        } catch is CancellationError {
        } catch {
            if !Task.isCancelled {
                rooms = []
                capabilities = []
                organization.clear()
                opened = false
                failed = true
            }
        }
    }

    private func create() async {
        guard opened, !busy else { return }
        let title = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !title.isEmpty else { return }
        busy = true
        defer { busy = false }
        do {
            let reply = try await Wire.send(.init(command: "create", name: title), via: account)
            guard let room = reply.room, let rooms = reply.rooms, rooms.contains(room) else { throw Wire.Failure.invalid }
            self.rooms = rooms
            openFromNewChat(room)
        } catch { groupCreationFailed = true }
    }

    private var hasSearch: Bool {
        !searchText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    private var searchRows: some View {
        ForEach(searchHits) { hit in
            if let room = rooms.first(where: { $0.id == hit.room && !$0.needsDirectInvitation }) {
                Button { Task { await validate(hit, in: room) } } label: {
                    VStack(alignment: .leading, spacing: Theme.Spacing.tight) {
                        Text(room.name).font(.caption).foregroundStyle(.secondary)
                        Text(hit.text).lineLimit(3)
                    }
                }
                .buttonStyle(.plain)
                .disabled(openingSearchHit)
            }
        }
    }

    private func lookup(_ value: String) async {
        searchHits = []
        searchFailed = false
        searching = false
        guard !value.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
        searching = true
        defer { if searchText == value { searching = false } }
        do {
            try await Task.sleep(for: .milliseconds(220))
            let snapshot = try await Wire.send(.init(command: "search", query: value), via: account)
            try Task.checkCancellation()
            guard searchText == value, let hits = snapshot.hits else { return }
            searchHits = hits
        } catch is CancellationError {
        } catch {
            if searchText == value { searchFailed = true }
        }
    }

    private func validate(_ hit: Wire.SearchHit, in room: Wire.Room) async {
        guard !openingSearchHit else { return }
        openingSearchHit = true
        defer { openingSearchHit = false }
        do {
            let current = try await Wire.send(.init(command: "timeline", room: room.id), via: account)
            if current.messages?.contains(where: { $0.id == hit.message && $0.hasContent }) == true {
                searchText = ""
                archived = organization.settings?.archivedRooms.contains(room.id) == true
                folder = nil
                favoriteFocus = hit.message
                selectRoom(room)
            } else {
                await lookup(searchText)
            }
        } catch {
            if !Task.isCancelled { searchFailed = true }
        }
    }
}

struct IskraXGroupConversation: View {
    typealias Wire = IskraXGroupWire
    let account: IskraXAccountClient
    let room: Wire.Room
    let drafts: IskraXGroupDrafts
    let focus: String?
    let onPreview: (Wire.RoomPreview?) -> Void
    let threadRoot: String?
    let onEnableSettings: () -> Void
    @State private var organization: IskraXGroupOrganization
    @State private var focusedFavorite = false

    #if ISKRA_X_STANDALONE
    private struct EditDraft {
        let id: String
        let original: String
        let message: Message
        var text: String
    }

    private struct PendingChange {
        let id: String
        let change: Wire.MessageChange
        let nonce: String
        let original: String?
    }

    private struct ThreadDestination: Hashable, Identifiable {
        let id: String
        var focus: String?
    }

    private struct ForwardSelection: Identifiable {
        let lines: [Wire.Line]
        let id = UUID()
    }

    @State private var openThread: ThreadDestination?
    @State private var forwarding: ForwardSelection?
    @State private var selectedMessages: Set<String>?
    @State private var confirmingSelectionDelete = false
    @State private var showingPoll = false
    @State private var pollChangePending = false
    @State private var endingPoll: String?
    @State private var confirmingPollEnd = false
    @AppStorage(ThreadSettings.shownKey) private var threadsShown = ThreadSettings.shown()
    @AppStorage(ThreadSettings.hidesRepliesKey) private var hidesThreadReplies = ThreadSettings.hidesRepliesByDefault

    @State private var editing: EditDraft?
    @State private var pendingChange: PendingChange?
    @State private var deleteTarget: String?
    @State private var showingDelete = false
    @State private var reactionTarget: String?
    @State private var showingReaction = false
    @State private var emoji = ""
    #endif

    @State private var presentation: IskraXGroupPresentation?
    @State private var draft = ""
    @State private var replyingTo: String?
    @State private var attempt: (text: String, reply: String?, nonce: String)?
    @State private var busy = false
    @State private var failed = false
    @State private var showingInfo = false
    private enum DetailSelection { case message(String), file(String) }
    @State private var detailSelection: DetailSelection?
    @State private var showingDeliverySettings = false
    @State private var syncReport: Wire.SyncReport?
    @State private var deliveryAttempt = 0
    @State private var deliveryUnavailable = false
    @Environment(\.scenePhase) private var scenePhase
    @State private var receiptAttempt: (id: String, nonce: String)?
    @State private var queuedReceipts: Set<String> = []
    #if ISKRA_X_STANDALONE
    @State private var attachmentTransfer: IskraXGroupAttachmentSheet.Mode?
    @State private var showingStickers = false
    @State private var pickedSticker: Data?
    @State private var stickerPreviews: [String: Data] = [:]
    #endif

    init(account: IskraXAccountClient, room: Wire.Room, drafts: IskraXGroupDrafts,
         organization: IskraXGroupOrganization? = nil, focus: String? = nil,
         onPreview: @escaping (Wire.RoomPreview?) -> Void = { _ in }, threadRoot: String? = nil,
         onEnableSettings: @escaping () -> Void) {
        self.account = account
        self.room = room
        self.drafts = drafts
        self.focus = focus
        self.onPreview = onPreview
        self.threadRoot = threadRoot
        self.onEnableSettings = onEnableSettings
        _organization = State(initialValue: organization ?? IskraXGroupOrganization(account: account))
    }

    private var lines: [Wire.Line] { presentation?.lines ?? [] }
    private var storesDraft: Bool { threadRoot == nil && presentation?.capabilities.contains("group_shared_drafts") == true }
    #if ISKRA_X_STANDALONE
    private var supportsRichMessages: Bool { presentation?.capabilities.contains("group_rich_messages") == true }
    private var threadsEnabled: Bool {
        supportsRichMessages && ThreadSettings.usesThreads(isDirect: room.direct != nil,
            memberCount: presentation?.room.memberCount ?? room.memberCount, shown: threadsShown)
    }
    private var timelineLines: [Wire.Line] {
        if let threadRoot {
            return lines.filter { $0.id == threadRoot || $0.threadRoot == threadRoot }
        }
        if threadsEnabled && hidesThreadReplies {
            let roots = Set(lines.lazy.filter { $0.threadRoot == nil }.map(\.id))
            return lines.filter { $0.threadRoot.map { !roots.contains($0) } ?? true }
        }
        return lines
    }
    #else
    private var timelineLines: [Wire.Line] { lines }
    #endif
    private var currentDraft: String { storesDraft ? drafts.rooms[room.id]?.text ?? "" : draft }
    private var composing: Binding<String> { Binding(get: { currentDraft }, set: updateDraft) }

    private func updateDraft(_ text: String) {
        if storesDraft { drafts.change(text, in: room.id) } else { draft = text }
    }

    var body: some View {
        let byID = Dictionary(lines.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        let lastRead = organization.settings?.readAnchor(in: room.id, messages: lines)
        let lastReceipt = presentation?.lastReadReceipt
        #if ISKRA_X_STANDALONE
        let repliesByRoot = threadsEnabled && threadRoot == nil
            ? Dictionary(grouping: lines.filter { $0.threadRoot != nil && !$0.deleted }, by: \.threadRoot) : [:]
        #endif
        let visibleLines = timelineLines
        let dayStarts = dayDividers(in: visibleLines)
        ScrollViewReader { scroll in
            ScrollView {
                LazyVStack(spacing: 0) {
                    ForEach(visibleLines) { line in
                        if let day = dayStarts[line.id] { DayDividerView(date: day) }
                        if let message = line.message(quoted: line.replyTo.flatMap { byID[$0] },
                                                      disclosesRead: presentation?.disclosesRead == true,
                                                      carriesReadMark: lastReceipt == line.id) {
                            #if ISKRA_X_STANDALONE
                            if let selectedMessages {
                                Button {
                                    toggleSelection(line.id)
                                } label: {
                                    HStack {
                                        SelectionMark(isOn: selectedMessages.contains(line.id))
                                        IskraXTextMessageRow(message: message, isOneToOne: room.direct != nil)
                                            .environment(\.messageMenu, nil)
                                            .allowsHitTesting(false)
                                    }
                                    .contentShape(.rect)
                                }
                                .buttonStyle(.plain)
                                .disabled(line.deleted)
                                .accessibilityAddTraits(selectedMessages.contains(line.id) ? .isSelected : [])
                                .id(line.id)
                            } else {
                                VStack(alignment: message.isOwn ? .trailing : .leading, spacing: 0) {
                                    standaloneRow(message, line: line, scroll: scroll)
                                    if let replies = repliesByRoot[line.id], let latest = replies.last {
                                        ThreadLine(thread: ThreadSummaryPreview(replies: replies.count,
                                            latestSender: latest.displayName, latestText: latest.previewText)) {
                                            showThread(line.id)
                                        }
                                    }
                                }
                                .frame(maxWidth: .infinity, alignment: message.isOwn ? .trailing : .leading)
                                .id(line.id)
                            }
                            #else
                            MessageRow(message: message, isOneToOne: room.direct != nil,
                                       handlers: MessageHandlers(onReply: { replyingTo = line.id }, favorite: favoriteAction(line), onOpenReply: { id in
                                withAnimation(.smooth) { scroll.scrollTo(id, anchor: .center) }
                            }, supportedActions: [], allowsReply: presentation?.canCompose == true, allowsRetry: false))
                            .id(line.id)
                            #endif
                        } else {
                            unclocked(line).id(line.id)
                        }
                        if lastRead == line.id {
                            Text(IskraXGroupStrings.text("Read up to here"))
                                .font(.caption2).foregroundStyle(.secondary)
                                .padding(.vertical, Theme.Spacing.tight)
                        }
                    }
                }
                .padding(.horizontal, Theme.Spacing.roomy)
                .padding(.vertical, Theme.Spacing.close)
            }
            .scrollDismissesKeyboard(.interactively)
            .defaultScrollAnchor(.bottom)
            .onChange(of: lines.map(\.id), initial: true) { _, _ in
                guard !focusedFavorite, let focus, let line = byID[focus], line.hasContent else { return }
                focusedFavorite = true
                jump(to: line.id, using: scroll)
            }
            .pageSheet(isPresented: $showingInfo, onDismiss: {
                let selection = detailSelection
                detailSelection = nil
                switch selection {
                case let .message(id): jump(to: id, using: scroll)
                case let .file(id):
                    #if ISKRA_X_STANDALONE
                    if let line = byID[id], let file = presentation?.visibleAttachment(for: line) {
                        attachmentTransfer = .download(id, file)
                    }
                    #else
                    jump(to: id, using: scroll)
                    #endif
                case nil: break
                }
            }) { roomDetails }
        }
        #if !ISKRA_X_STANDALONE
        .messageMenuLayer()
        #endif
        .refreshable { await load() }
        .overlay {
            if presentation == nil {
                if busy { ProgressView() }
                else {
                    ContentUnavailableView {
                        Label(Strings.Room.loadFailedTitle, systemImage: "exclamationmark.bubble")
                    } actions: {
                        Button(String(app: Strings.Room.tryAgain)) { Task { await load() } }
                    }
                }
            }
        }
        .safeAreaInset(edge: .bottom) {
            if let presentation {
                VStack(spacing: Theme.Spacing.tight) {
                    if let syncReport, syncReport.status != .synchronized {
                        syncStatus(syncReport)
                    } else if deliveryUnavailable && presentation.queuedCount > 0 {
                        Button(IskraXGroupStrings.text("Could not synchronize. Try again")) { scheduleDelivery() }
                            .font(.caption)
                    } else if presentation.canCompose, presentation.queuedCount > 0, syncReport == nil {
                        Text(presentation.deliveryNotice).font(.caption).foregroundStyle(.secondary)
                    }
                    if presentation.canCompose {
                        #if ISKRA_X_STANDALONE
                        if selectedMessages != nil { selectionBar }
                        else { standaloneComposer.disabled(busy || pendingChange != nil) }
                        #else
                        MessageComposer(draft: composing, context: replyContext, onCancelContext: { replyingTo = nil },
                                        onSend: { Task { await send() } }, onChoosePhoto: {}, onChooseFile: {}, textOnly: true)
                            .disabled(busy)
                        #endif
                        if storesDraft, drafts.rooms[room.id]?.failed == true {
                            Button {
                                Task { await drafts.flush(room.id) }
                            } label: {
                                Label(IskraXGroupStrings.text("Draft not saved. Try again"), systemImage: "exclamationmark.circle")
                            }
                            .font(.caption)
                        }
                    } else {
                        Text(presentation.deliveryNotice).padding(Theme.Spacing.roomy)
                    }
                }
            }
        }
        .navigationTitle(threadRoot == nil ? (presentation?.room.name ?? room.name) : String(app: Strings.Thread.title))
        .chatWallpaper()
        .toolbarTitleDisplayMode(.inline)
        #if ISKRA_X_STANDALONE
        .navigationDestination(item: $openThread) { thread in
            IskraXGroupConversation(account: account, room: room, drafts: drafts, organization: organization,
                                    focus: thread.focus, threadRoot: thread.id, onEnableSettings: onEnableSettings)
                .id(thread.id)
        }
        .pageSheet(item: $forwarding) { selection in
            IskraXForwardPicker(account: account, sourceRoom: room.id, lines: selection.lines) { destinations in
                selectedMessages = nil
                if destinations.contains(room.id) { Task { await load() } }
            }
        }
        .pageSheet(isPresented: $showingPoll) {
            PollComposer(onSend: { draft in
                try await createPoll(draft)
                showingPoll = false
            }, onBack: { showingPoll = false })
        }
        .confirmationDialog(String(app: Strings.Poll.endConfirmTitle), isPresented: $confirmingPollEnd,
                            titleVisibility: .visible) {
            Button(String(app: Strings.Poll.end), role: .destructive) {
                guard let id = endingPoll else { return }
                Task { await changePoll(id, choices: nil) }
            }
            Button(String(app: Strings.Folders.cancel), role: .cancel) {}
        } message: {
            Text(Strings.Poll.endConfirmMessage)
        }
        .sheet(item: $attachmentTransfer) { transfer in
            IskraXGroupAttachmentSheet(account: account, room: room.id, mode: transfer, threadRoot: threadRoot, didOpenSticker: { id, bytes in
                if stickerPreviews.count >= 16 { stickerPreviews.removeAll(keepingCapacity: true) }
                stickerPreviews[id] = bytes
            }) { messages in
                guard let presentation else { return }
                self.presentation = IskraXGroupPresentation(room: presentation.room, lines: messages,
                                                            capabilities: presentation.capabilities)
                replyingTo = nil
                scheduleDelivery()
            }
        }
        .sheet(isPresented: $showingStickers, onDismiss: {
            if let pickedSticker {
                attachmentTransfer = .send(replyingTo, sticker: pickedSticker)
                self.pickedSticker = nil
            }
        }) {
            IskraXStickerPicker(account: account) { sticker in
                pickedSticker = sticker
                showingStickers = false
            }
        }
        #endif
        .toolbar {
            if let presentation, presentation.canCompose, presentation.capabilities.contains("group_delivery") {
                ToolbarItem(placement: .primaryAction) {
                    Button { scheduleDelivery() } label: {
                        Image(systemName: "arrow.clockwise")
                            .accessibilityLabel(IskraXGroupStrings.text("Synchronize group"))
                    }
                    .disabled(busy)
                }
            }
            #if ISKRA_X_STANDALONE
            IskraXRoomIdentityToolbar(name: threadRoot == nil ? (presentation?.room.name ?? room.name) : String(app: Strings.Thread.title),
                                      subtitle: threadRoot == nil ? IskraXGroupStrings.text(room.direct == nil ? "Native Iskra X profile" : "Native direct chat") : room.name) {
                if presentation != nil { showingInfo = true }
            }
            #else
            ToolbarItem(placement: .principal) {
                RoomTitle(name: presentation?.room.name ?? room.name, privacy: .protected,
                          subtitle: threadRoot == nil ? IskraXGroupStrings.text(room.direct == nil ? "Native Iskra X profile" : "Native direct chat") : room.name) {
                    showingInfo = true
                }
                    .disabled(presentation == nil)
            }
            #endif
        }
        .onAppear { Task { await load() } }
        .onChange(of: projectedPreview, initial: true) { _, preview in
            if presentation != nil, threadRoot == nil { onPreview(preview) }
        }
        .task(id: deliveryAttempt) {
            guard deliveryAttempt > 0, scenePhase == .active else { return }
            await deliverQueuedChanges()
        }
        .onChange(of: scenePhase) { _, phase in
            if phase == .active, (presentation?.queuedCount ?? 0) > 0 { scheduleDelivery() }
        }
        .onDisappear {
            #if ISKRA_X_STANDALONE && os(iOS)
            if threadRoot != nil { dismissThreadKeyboard() }
            #endif
            drafts.focus(false, in: room.id)
            Task { await drafts.flush(room.id) }
        }
        .alert(String(app: Strings.Problem.title), isPresented: $failed) {
            #if ISKRA_X_STANDALONE
            if pendingChange != nil {
                Button(String(app: Strings.Room.tryAgain)) { Task { await commitChange() } }
                Button(String(app: Strings.Folders.cancel), role: .cancel) { pendingChange = nil }
            } else if let receiptAttempt {
                Button(String(app: Strings.Room.tryAgain)) { Task { await sendReadReceipt(receiptAttempt.id) } }
                Button(String(app: Strings.Folders.cancel), role: .cancel) { self.receiptAttempt = nil }
            } else {
                Button(String(app: Strings.Room.tryAgain)) { Task { await load() } }
            }
            #else
            Button(String(app: Strings.Room.tryAgain)) { Task { await load() } }
            #endif
        }
        .alert(String(app: Strings.Problem.title), isPresented: $organization.failed) {
            Button(String(app: Strings.Room.tryAgain)) { Task { await refreshOrganization() } }
            Button(String(app: Strings.Folders.cancel), role: .cancel) {}
        }
        #if ISKRA_X_STANDALONE
        .alert(String(app: Strings.MessageMenu.deleteConfirmTitle), isPresented: $showingDelete, presenting: deleteTarget) { id in
            Button(String(app: Strings.MessageMenu.delete), role: .destructive) {
                Task { await startChange(.delete, id: id) }
            }
            Button(String(app: Strings.Folders.cancel), role: .cancel) {}
        } message: { _ in
            Text(Strings.MessageMenu.deleteConfirmMessage)
        }
        .alert(String(app: Strings.MessageMenu.addReaction), isPresented: $showingReaction, presenting: reactionTarget) { id in
            TextField(String(app: Strings.MessageMenu.emoji), text: $emoji)
            Button(String(app: Strings.MessageMenu.addReaction)) {
                let entered = emoji
                Task { await startChange(.reaction(emoji: entered, present: true), id: id) }
            }
            .disabled(!Wire.MessageChange.acceptsEmoji(emoji))
            Button(String(app: Strings.Folders.cancel), role: .cancel) {}
        }
        #endif
        .pageSheet(isPresented: $showingDeliverySettings, onDismiss: {
            scheduleDelivery()
            Task {
                if storesDraft { try? await drafts.restore(room.id) }
                await refreshOrganization()
            }
        }) {
            if let presentation {
                IskraXGroupDeliverySettingsView(account: account, capabilities: presentation.capabilities, drafts: drafts)
            }
        }
    }

    @ViewBuilder
    private var roomDetails: some View {
        if let presentation {
            IskraXGroupDetails(account: account, presentation: presentation, syncReport: syncReport,
                              thread: threadRoot, onOpenMessage: { id in
                detailSelection = .message(id)
                showingInfo = false
            }, onOpenFile: { id in
                detailSelection = .file(id)
                showingInfo = false
            }, onInvite: { room, report in
                self.presentation = IskraXGroupPresentation(room: room, lines: presentation.lines,
                                                            capabilities: presentation.capabilities)
                syncReport = report
            }, onMembershipChange: { room, messages, report in
                self.presentation = IskraXGroupPresentation(room: room, lines: messages, capabilities: presentation.capabilities)
                syncReport = report
            }, onDirectPolicy: { room, messages in
                self.presentation = IskraXGroupPresentation(room: room, lines: messages ?? lines,
                                                           capabilities: presentation.capabilities)
                if room.direct?.receipts != true {
                    receiptAttempt = nil
                    queuedReceipts = []
                }
                syncReport = nil
            }, onEnableSettings: {
                showingInfo = false
                onEnableSettings()
            })
        }
    }

    private func jump(to id: String, using scroll: ScrollViewProxy) {
        #if ISKRA_X_STANDALONE
        if threadRoot == nil, !timelineLines.contains(where: { $0.id == id }),
           let root = lines.first(where: { $0.id == id })?.threadRoot {
            showThread(root, focus: id)
            return
        }
        #endif
        withAnimation(.smooth) { scroll.scrollTo(id, anchor: .center) }
    }

    private func dayDividers(in lines: [Wire.Line]) -> [String: Date] {
        let calendar = Calendar.autoupdatingCurrent
        var dividers: [String: Date] = [:]
        var previous: Date?
        for line in lines {
            guard let milliseconds = line.timestampMs else { continue }
            let day = calendar.startOfDay(for: Date(timeIntervalSince1970: Double(milliseconds) / 1_000))
            if day != previous { dividers[line.id] = day }
            previous = day
        }
        return dividers
    }

    private func refreshOrganization() async {
        if presentation?.capabilities.contains("group_organization") == true { await organization.refresh() }
    }

    private func hasOrganizationActions(_ line: Wire.Line) -> Bool {
        !busy && !organization.busy && presentation?.canCompose == true && organization.shared
            && line.text != nil && !line.deleted
    }

    private func favoriteAction(_ line: Wire.Line) -> (title: LocalizedStringResource, isSaved: Bool, toggle: () -> Void)? {
        guard hasOrganizationActions(line), let settings = organization.settings else { return nil }
        let saved = settings.includes(line.id, in: room.id)
        return (IskraXGroupStrings.resource(saved ? "Remove saved message" : "Save message"), saved, {
            guard let current = lines.first(where: { $0.id == line.id }), hasOrganizationActions(current) else { return }
            Task { await organization.apply(.favorite(room: room.id, message: line.id, present: !saved)) }
        })
    }

    private func readHereAction(_ line: Wire.Line) -> (title: LocalizedStringResource, mark: () -> Void)? {
        guard hasOrganizationActions(line) else { return nil }
        let isAnchor = organization.settings?.readAnchor(in: room.id, messages: lines) == line.id
        return (IskraXGroupStrings.resource(isAnchor ? "Clear read marker" : "Mark read up to here"), {
            guard let current = lines.first(where: { $0.id == line.id }), hasOrganizationActions(current) else { return }
            Task { await organization.apply(.readAnchor(room: room.id, message: isAnchor ? nil : line.id)) }
        })
    }

    private func readReceiptAction(_ line: Wire.Line) -> (title: LocalizedStringResource, send: () -> Void)? {
        guard !busy, presentation?.canSendReadReceipt(for: line) == true, !queuedReceipts.contains(line.id) else { return nil }
        return (IskraXGroupStrings.resource("Send read receipt"), {
            Task { await sendReadReceipt(line.id) }
        })
    }

    private func sendReadReceipt(_ id: String) async {
        guard !busy, let current = presentation, let line = lines.first(where: { $0.id == id }),
              current.canSendReadReceipt(for: line), !queuedReceipts.contains(id) else { return }
        busy = true
        defer { busy = false }
        do {
            let latest = try await IskraXGroupPresentation.read(room: room.id, via: account)
            presentation = latest
            guard let verified = latest.lines.first(where: { $0.id == id }), latest.canSendReadReceipt(for: verified) else {
                receiptAttempt = nil
                throw Wire.Failure.rejected
            }
            let nonce = try receiptAttempt.flatMap { $0.id == id ? $0.nonce : nil } ?? IskraXNativeConversationClient.nonce()
            receiptAttempt = (id, nonce)
            let response = try await Wire.send(.init(command: "send_read_receipt", room: room.id, nonce: nonce, eventId: id), via: account)
            guard let messages = response.messages else { throw Wire.Failure.invalid }
            presentation = IskraXGroupPresentation(room: latest.room, lines: messages, capabilities: latest.capabilities)
            queuedReceipts.insert(id)
            receiptAttempt = nil
            scheduleDelivery()
        } catch is CancellationError {
        } catch { failed = true }
    }

    #if ISKRA_X_STANDALONE
    private func standaloneRow(_ message: Message, line: Wire.Line, scroll: ScrollViewProxy) -> some View {
        let canChange = !busy && pendingChange == nil
        let canEdit = canChange && editing == nil && line.text != nil && presentation?.canEditOrDelete(line) == true
        let canDelete = canChange && presentation?.canEditOrDelete(line) == true
        let canReact = canChange && presentation?.canReact(to: line) == true
        return IskraXTextMessageRow(
            message: message, isOneToOne: room.direct != nil,
            onReply: presentation?.canCompose == true && editing == nil && !line.deleted ? { replyingTo = line.id } : nil,
            onOpenReply: { id in jump(to: id, using: scroll) },
            onEdit: canEdit ? { beginEdit(line.id) } : nil,
            onDelete: canDelete ? {
                deleteTarget = line.id
                showingDelete = true
            } : nil,
            onReaction: canReact ? { key in beginReaction(line.id, key: key) } : nil,
            onForward: supportsRichMessages && line.canForward ? {
                forwarding = ForwardSelection(lines: [line])
            } : nil,
            onThread: threadsEnabled && threadRoot == nil && !line.deleted ? {
                showThread(line.threadRoot ?? line.id)
            } : nil,
            onSelect: supportsRichMessages && !line.deleted ? { selectedMessages = [line.id] } : nil,
            onVote: !pollChangePending && presentation?.canCompose == true && line.poll?.ended == false ? { choices in
                Task { await changePoll(line.id, choices: choices.compactMap(Int.init)) }
            } : nil,
            onEndPoll: !pollChangePending && presentation?.canCompose == true && line.outgoing && line.poll?.ended == false ? {
                endingPoll = line.id
                confirmingPollEnd = true
            } : nil,
            favorite: favoriteAction(line), readHere: readHereAction(line), readReceipt: readReceiptAction(line),
            file: attachmentAction(line),
            stickerPreview: line.deleted ? nil : stickerPreviews[line.id],
            saveSticker: line.attachment?.sticker == true && !line.deleted ? {
                if let file = presentation?.visibleAttachment(for: line) {
                    attachmentTransfer = .download(line.id, file, saveSticker: true)
                }
            } : nil,
            onRetry: !busy && line.retryable == true && presentation?.canCompose == true ? {
                Task { await retry(line.id) }
            } : nil
        )
    }

    private func attachmentAction(_ line: Wire.Line) -> (name: String, size: String, sticker: Bool, open: () -> Void)? {
        guard let file = presentation?.visibleAttachment(for: line) else { return nil }
        let size = ByteCountFormatter.string(fromByteCount: file.bytes, countStyle: .file)
        return (file.filename, size, file.sticker == true, { attachmentTransfer = .download(line.id, file) })
    }

    private func retry(_ id: String) async {
        guard !busy, let current = presentation, current.canCompose,
              current.lines.first(where: { $0.id == id })?.retryable == true else { return }
        busy = true
        do {
            let result = try await Wire.send(.init(command: "retry_message", room: room.id, eventId: id), via: account)
            guard let messages = result.messages else { throw Wire.Failure.invalid }
            presentation = IskraXGroupPresentation(room: current.room, lines: messages, capabilities: current.capabilities)
            scheduleDelivery()
            busy = false
        } catch {
            busy = false
            if !Task.isCancelled { failed = true }
        }
    }

    private var standaloneComposer: some View {
        let text = Binding(get: { editing?.text ?? currentDraft }, set: { value in
            if editing != nil { editing?.text = value } else { updateDraft(value) }
        })
        let context = editing.map { ComposerContext.editing($0.message) } ?? replyContext
        let canSubmit = editing.map {
            $0.text.utf8.count <= 16 * 1024 && !$0.text.utf8.elementsEqual($0.original.utf8)
        } ?? true
        return IskraXTextComposer(draft: text, context: context, onCancelContext: {
            if editing != nil { editing = nil } else { replyingTo = nil }
        }, canSubmit: canSubmit, onFocusChange: { focused in
            if storesDraft { drafts.focus(focused, in: room.id) }
        }, onSend: {
            if let editing {
                Task { await startChange(.edit(editing.text), id: editing.id, original: editing.original) }
            } else {
                Task { await send() }
            }
        }, onChooseAttachment: presentation?.capabilities.contains("native_attachments") == true ? { source in
            attachmentTransfer = .send(replyingTo, source: source)
        } : nil, onChoosePoll: supportsRichMessages && room.direct == nil ? {
            showingPoll = true
        } : nil, onChooseSticker: presentation?.capabilities.contains("native_stickers") == true ? {
            showingStickers = true
        } : nil)
    }

    private func toggleSelection(_ id: String) {
        guard var selection = selectedMessages else { return }
        if !selection.insert(id).inserted { selection.remove(id) }
        selectedMessages = selection.isEmpty ? nil : selection
    }

    private func showThread(_ id: String, focus: String? = nil) {
        #if os(iOS)
        dismissThreadKeyboard()
        #endif
        openThread = ThreadDestination(id: id, focus: focus)
    }

    #if os(iOS)
    private func dismissThreadKeyboard() {
        UIApplication.shared.sendAction(#selector(UIResponder.resignFirstResponder), to: nil, from: nil, for: nil)
    }
    #endif

    private var selectionBar: some View {
        let lines = timelineLines.filter { selectedMessages?.contains($0.id) == true && !$0.deleted }
        let words = lines.filter { $0.text != nil }
        return MessageSelectionBar(count: lines.count,
            canDelete: !busy && !lines.isEmpty && lines.allSatisfy { presentation?.canEditOrDelete($0) == true },
            canForward: !lines.isEmpty && lines.allSatisfy(\.canForward), canCopy: !words.isEmpty,
            onCancel: { selectedMessages = nil },
            onDelete: { confirmingSelectionDelete = true },
            onForward: { forwarding = ForwardSelection(lines: lines) },
            onCopy: {
                let text = words.map { line in
                    let words = line.text ?? ""
                    guard lines.count > 1, let timestamp = line.timestampMs else { return words }
                    let date = Date(timeIntervalSince1970: Double(timestamp) / 1000)
                    return "\(line.displayName), [\(date.formatted(date: .numeric, time: .shortened))]\n\(words)"
                }.joined(separator: "\n\n")
                Clipboard.copy(text)
                selectedMessages = nil
            })
            .confirmationDialog(Text(Strings.Message.Selection.deleteTitle), isPresented: $confirmingSelectionDelete,
                                titleVisibility: .visible) {
                Button(String(app: Strings.Message.Menu.delete), role: .destructive) {
                    Task { await deleteSelected(lines) }
                }
            } message: {
                Text(Strings.Message.Selection.deleteMessage)
            }
    }

    private func deleteSelected(_ selected: [Wire.Line]) async {
        guard !busy else { return }
        for line in selected {
            await startChange(.delete, id: line.id)
            if pendingChange != nil { return }
        }
        selectedMessages = nil
    }

    private func createPoll(_ draft: PollDraft) async throws {
        let input = try Wire.PollInput(draft)
        let nonce = try IskraXNativeConversationClient.nonce()
        try await applyPoll(.init(command: "create_poll", room: room.id, nonce: nonce,
                                  threadRoot: threadRoot, poll: input))
    }

    private func changePoll(_ id: String, choices: [Int]?) async {
        do {
            let nonce = try IskraXNativeConversationClient.nonce()
            try await applyPoll(.init(command: choices == nil ? "end_poll" : "vote_poll",
                                      room: room.id, nonce: nonce, eventId: id, choices: choices))
        } catch is CancellationError {
        } catch { failed = true }
    }

    private func applyPoll(_ command: Wire.Request) async throws {
        guard !pollChangePending else { throw Wire.Failure.rejected }
        pollChangePending = true
        defer { pollChangePending = false }
        while busy { try await Task.sleep(for: .milliseconds(150)) }
        guard let current = presentation, current.canCompose, supportsRichMessages else { throw Wire.Failure.rejected }
        busy = true
        defer { busy = false }
        let changed = try await Wire.send(command, via: account)
        guard let messages = changed.messages else { throw Wire.Failure.invalid }
        presentation = IskraXGroupPresentation(room: current.room, lines: messages, capabilities: current.capabilities)
        scheduleDelivery()
    }

    private func beginEdit(_ id: String) {
        guard !busy, pendingChange == nil, editing == nil, let line = lines.first(where: { $0.id == id }),
              presentation?.canEditOrDelete(line) == true, let text = line.text,
              let message = line.message(quoted: nil) else { return }
        editing = EditDraft(id: id, original: text, message: message, text: text)
    }

    private func beginReaction(_ id: String, key: String?) {
        guard !busy, pendingChange == nil, let line = lines.first(where: { $0.id == id }),
              presentation?.canReact(to: line) == true else { return }
        if let key {
            let present = !line.hasOwnReaction(key)
            Task { await startChange(.reaction(emoji: key, present: present), id: id) }
        } else {
            reactionTarget = id
            emoji = ""
            showingReaction = true
        }
    }

    private func startChange(_ change: Wire.MessageChange, id: String, original: String? = nil) async {
        guard !busy, pendingChange == nil else { return }
        if case let .reaction(emoji, _) = change, !Wire.MessageChange.acceptsEmoji(emoji) { return }
        if case let .edit(text) = change,
           text.utf8.count > 16 * 1024 || text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { return }
        do {
            pendingChange = PendingChange(id: id, change: change, nonce: try IskraXNativeConversationClient.nonce(), original: original)
            await commitChange()
        } catch { failed = true }
    }

    private func commitChange() async {
        guard !busy, let attempt = pendingChange else { return }
        busy = true
        defer { busy = false }
        do {
            let latest = try await IskraXGroupPresentation.read(room: room.id, via: account)
            presentation = latest
            guard latest.canChangeMessages, let current = latest.lines.first(where: { $0.id == attempt.id }),
                  attempt.change.isAuthorized(for: current) else {
                pendingChange = nil
                if editing?.id == attempt.id { editing = nil }
                throw Wire.Failure.rejected
            }
            syncReport = nil
            if !attempt.change.isApplied(to: current) {
                if let original = attempt.original, current.text?.utf8.elementsEqual(original.utf8) != true {
                    pendingChange = nil
                    editing = nil
                    throw Wire.Failure.rejected
                }
                let result = try await Wire.send(.init(command: "change_message", room: room.id, nonce: attempt.nonce,
                                                      eventId: attempt.id, change: attempt.change), via: account)
                guard let messages = result.messages, let line = messages.first(where: { $0.id == attempt.id }),
                      attempt.change.isApplied(to: line) else { throw Wire.Failure.invalid }
                presentation = IskraXGroupPresentation(room: latest.room, lines: messages, capabilities: latest.capabilities)
            }
            if case .edit = attempt.change { editing = nil }
            if case .delete = attempt.change {
                if editing?.id == attempt.id { editing = nil }
                if replyingTo == attempt.id { replyingTo = nil }
            }
            pendingChange = nil
            scheduleDelivery()
        } catch { failed = true }
    }

    #endif

    private func syncStatus(_ report: Wire.SyncReport) -> some View {
        VStack(spacing: Theme.Spacing.tight) {
            Text(report.heading).font(.caption.weight(.medium))
            if report.status == .routeRequired || report.status == .waitingForContact {
                Button(IskraXGroupStrings.text("Group delivery settings")) { showingDeliverySettings = true }
                    .font(.caption)
            } else if report.status == .waitingForRelay {
                Button(String(app: Strings.Room.tryAgain)) { scheduleDelivery() }
                    .font(.caption)
            }
        }
        .foregroundStyle(.secondary)
    }

    private var replyContext: ComposerContext? {
        guard let id = replyingTo, let line = lines.first(where: { $0.id == id && !$0.deleted }),
              let message = line.message(quoted: nil) else { return nil }
        return .replying(message)
    }

    private func unclocked(_ line: Wire.Line) -> some View {
        let body = line.deleted ? String(localized: CoreStrings.Preview.deleted)
            : line.text ?? String(localized: CoreStrings.Preview.unreadable)
        return VStack(alignment: .leading, spacing: Theme.Spacing.tight) {
            if !line.outgoing { Text(line.displayName).font(.caption).foregroundStyle(.secondary) }
            Text(body).messageBubble(line.outgoing ? .own : .incoming)
        }
        .frame(maxWidth: .infinity, alignment: line.outgoing ? .trailing : .leading)
    }

    private func load() async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        do {
            let latest = try await IskraXGroupPresentation.read(room: room.id, via: account)
            guard !Task.isCancelled else { return }
            if presentation?.room != latest.room || presentation?.queuedCount != latest.queuedCount { syncReport = nil }
            presentation = latest
            if latest.canCompose, storesDraft { try? await drafts.restore(room.id) }
            await refreshOrganization()
            if latest.queuedCount > 0 { scheduleDelivery() }
        } catch is CancellationError {
        } catch {
            if !Task.isCancelled {
                presentation = nil
                syncReport = nil
                showingInfo = false
                failed = true
            }
        }
    }

    private func send() async {
        let text = currentDraft
        let draftRevision = drafts.rooms[room.id]?.revision
        let reply = replyingTo
        guard let presentation, presentation.canCompose, !busy,
              !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
        if reply != nil, replyContext == nil { failed = true; return }
        busy = true
        defer { busy = false }
        do {
            let nonce: String
            if let attempt, attempt.text.utf8.elementsEqual(text.utf8), attempt.reply == reply { nonce = attempt.nonce }
            else {
                nonce = try IskraXNativeConversationClient.nonce()
                attempt = (text, reply, nonce)
            }
            let result = try await Wire.send(.init(command: "send", room: room.id, nonce: nonce, text: text,
                                                  replyTo: reply, threadRoot: threadRoot),
                                             via: account)
            guard let messages = result.messages else { throw Wire.Failure.invalid }
            self.presentation = IskraXGroupPresentation(room: presentation.room, lines: messages,
                                                        capabilities: presentation.capabilities)
            scheduleDelivery()
            attempt = nil
            if currentDraft.utf8.elementsEqual(text.utf8), replyingTo == reply,
               !storesDraft || drafts.rooms[room.id]?.revision == draftRevision {
                updateDraft("")
                replyingTo = nil
                if storesDraft { await drafts.flush(room.id) }
            }
        } catch { failed = true }
    }

    private func scheduleDelivery() {
        syncReport = nil
        deliveryUnavailable = false
        deliveryAttempt += 1
    }

    private var projectedPreview: Wire.RoomPreview? {
        lines.last.map {
            Wire.RoomPreview(text: ($0.text ?? $0.poll?.question).map { String($0.prefix(240)) }, attachment: $0.attachment,
                             deleted: $0.deleted, timestampMs: $0.timestampMs, status: $0.status, outgoing: $0.outgoing)
        }
    }

    private func deliverQueuedChanges() async {
        for delay in [0, 3, 10, 25] {
            do {
                try await Task.sleep(for: .seconds(delay))
                while busy { try await Task.sleep(for: .milliseconds(150)) }
            } catch { return }
            guard !Task.isCancelled, scenePhase == .active else { return }
            guard await synchronize() == .waitingForRelay else { return }
        }
    }

    private func synchronize() async -> Wire.SyncReport.Status? {
        guard let presentation, presentation.canCompose, presentation.capabilities.contains("group_delivery"), !busy else { return nil }
        busy = true
        defer { busy = false }
        do {
            let snapshot = try await Wire.send(.init(command: "sync", room: room.id), via: account)
            try Task.checkCancellation()
            guard let updated = snapshot.room, updated.id == room.id, let messages = snapshot.messages,
                  let report = snapshot.sync, report.published >= 0, report.received >= 0, report.queued >= 0 else {
                throw Wire.Failure.invalid
            }
            self.presentation = IskraXGroupPresentation(room: updated, lines: messages, capabilities: presentation.capabilities,
                                                       pending: report.queued)
            syncReport = report
            if updated.status == .active, storesDraft { try? await drafts.restore(room.id) }
            await refreshOrganization()
            return report.status
        } catch is CancellationError {
            return nil
        } catch {
            if !Task.isCancelled { deliveryUnavailable = true }
            return nil
        }
    }
}

extension IskraXGroupWire {
    static func searchResults(in lines: [Line], thread: String?, term: String) -> [RoomSearchPage.Hit] {
        guard !term.isEmpty else { return [] }
        return lines.reversed().compactMap { line in
            guard line.hasContent, thread == nil || line.id == thread || line.threadRoot == thread,
                  let text = line.previewText, text.localizedStandardContains(term) else { return nil }
            return .init(id: line.id, senderName: line.displayName, excerpt: text,
                         timestamp: line.timestampMs.map { Date(timeIntervalSince1970: Double($0) / 1_000) })
        }
    }
}

private struct IskraXRoomSearch: View {
    let lines: [IskraXGroupWire.Line]
    let thread: String?
    let onOpen: (String) -> Void

    @State private var query = ""

    var body: some View {
        let term = query.trimmingCharacters(in: .whitespacesAndNewlines)
        let hits = IskraXGroupWire.searchResults(in: lines, thread: thread, term: term)
        RoomSearchPage(query: $query, hits: hits, foundNothing: !term.isEmpty && hits.isEmpty, onOpen: onOpen)
    }
}

private struct IskraXGroupDetails: View {
    let account: IskraXAccountClient
    let presentation: IskraXGroupPresentation
    let syncReport: IskraXGroupWire.SyncReport?
    let thread: String?
    let onOpenMessage: (String) -> Void
    let onOpenFile: (String) -> Void
    let onInvite: (IskraXGroupWire.Room, IskraXGroupWire.SyncReport) -> Void
    let onMembershipChange: (IskraXGroupWire.Room, [IskraXGroupWire.Line], IskraXGroupWire.SyncReport) -> Void
    let onDirectPolicy: (IskraXGroupWire.Room, [IskraXGroupWire.Line]?) -> Void
    let onEnableSettings: () -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var searching = false
    @State private var mayEnableSettings = false
    @State private var confirmingSettings = false
    @State private var enablingSettings = false
    @State private var settingsFailed = false
    #if ISKRA_X_STANDALONE
    @State private var canArchive = false
    #endif

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    ProfileHeaderLayout(name: presentation.room.name,
                                        subtitle: String(app: Strings.Room.participants(presentation.room.memberCount))) {
                        #if ISKRA_X_STANDALONE
                        IskraXAvatar(name: presentation.room.name, size: Theme.Size.avatarProfile)
                        #else
                        Avatar(name: presentation.room.name, url: nil, size: Theme.Size.avatarProfile)
                        #endif
                    }
                    .profileHeaderRow()
                    NavigationGlassGroup(spacing: Theme.Spacing.close) {
                        ProfileActionTile(title: Strings.Profile.search, systemImage: "magnifyingglass", isBusy: false) {
                            searching = true
                        }
                    }
                    .padding(.bottom, Theme.Spacing.close)
                    .profileHeaderRow()
                }
                IskraXRoomContentSections(contents: IskraXRoomContents(lines: presentation.lines,
                    showsFiles: presentation.capabilities.contains("native_attachments")),
                    includesMembers: presentation.canCompose && presentation.capabilities.contains("group_membership_controls"),
                    onOpenFile: onOpenFile) {
                    IskraXGroupRosterSection(account: account, room: presentation.room, updated: onMembershipChange)
                }
                if presentation.capabilities.contains("native_direct"), presentation.room.status == .active,
                   presentation.room.direct != nil {
                    IskraXDirectSettingsSection(account: account, room: presentation.room, updated: onDirectPolicy)
                }
                if presentation.canCompose, presentation.capabilities.contains("group_invites") {
                    Section {
                        NavigationLink {
                            IskraXGroupInvitationsView(account: account, describing: presentation.room)
                        } label: {
                            Label(IskraXGroupStrings.text("Your group contact descriptor"), systemImage: "person.text.rectangle")
                        }
                        NavigationLink {
                            IskraXGroupInviteContactView(account: account, room: presentation.room, onInvite: onInvite)
                        } label: {
                            Label(IskraXGroupStrings.text(presentation.room.direct == nil ? "Invite a verified contact" : "Invite a verified device"),
                                  systemImage: "person.badge.plus")
                        }
                    }
                }
                #if ISKRA_X_STANDALONE
                if presentation.capabilities.contains("public_room_directory"), presentation.room.direct == nil, presentation.canCompose {
                    IskraXRoomListingSettings(account: account, room: presentation.room.id)
                }
                if canArchive {
                    Section {
                        NavigationLink {
                            IskraXVaultCaptureView(account: account, room: presentation.room.id)
                        } label: {
                            Label {
                                Text("Encrypted history archive", tableName: "IskraXVaultCapture", bundle: .main)
                            } icon: { Image(systemName: "archivebox") }
                        }
                    }
                }
                #endif
                Section {
                    NavigationLink {
                        Form { deliveryDetails }
                            .formStyle(.groupedRows)
                            .navigationTitle(Text(Strings.Settings.connection))
                    } label: {
                        Label(Strings.Settings.connection, systemImage: "network")
                    }
                }
                if mayEnableSettings {
                    Section {
                        Button(IskraXGroupStrings.text("Use group for draft sync")) { confirmingSettings = true }
                            .disabled(enablingSettings)
                    }
                }
            }
            .formStyle(.groupedRows)
            .navigationTitle(Text(Strings.Room.detailsTitle))
            .navigationDestination(isPresented: $searching) {
                IskraXRoomSearch(lines: presentation.lines, thread: thread, onOpen: onOpenMessage)
            }
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(String(app: Strings.Folders.done)) { dismiss() }
                }
            }
        }
        .task {
            #if ISKRA_X_STANDALONE
            canArchive = presentation.room.status == .active ? await account.supportsVaultCapture() : false
            #endif
            guard presentation.canCompose, presentation.room.direct == nil, presentation.lines.isEmpty,
                  presentation.capabilities.contains("group_shared_drafts"),
                  let state = try? await IskraXGroupWire.send(.init(command: "settings_sync_status"), via: account) else { return }
            mayEnableSettings = state.settingsRoom == nil
        }
        .alert(IskraXGroupStrings.text("Use group for draft sync"), isPresented: $confirmingSettings) {
            Button(IskraXGroupStrings.text("Enable draft sync")) { Task { await enableSettings() } }
            Button(String(app: Strings.Folders.cancel), role: .cancel) {}
        } message: {
            Text(IskraXGroupStrings.text("Use an empty group with only your devices. It will move out of the chat list."))
        }
        .alert(IskraXGroupStrings.text("Draft sync needs an empty group with only your verified devices."), isPresented: $settingsFailed) {
            Button(String(app: Strings.Problem.ok), role: .cancel) {}
        }
    }

    @ViewBuilder
    private var deliveryDetails: some View {
        Section {
            Label(IskraXGroupStrings.text(presentation.room.direct == nil ? "Native Iskra X profile" : "Native direct chat"),
                  systemImage: "lock.shield")
            LabeledContent(IskraXGroupStrings.text("MLS epoch")) {
                Text(presentation.room.epoch, format: .number.grouping(.never))
            }
        }
        Section {
            LabeledContent(IskraXGroupStrings.text("Queued messages")) {
                Text(presentation.queuedCount, format: .number)
            }
            if let syncReport {
                LabeledContent(IskraXGroupStrings.text("Relay acknowledgements")) {
                    Text(syncReport.published, format: .number)
                }
                LabeledContent(IskraXGroupStrings.text("Messages received")) {
                    Text(syncReport.received, format: .number)
                }
            }
        } footer: {
            Text(presentation.deliveryNotice)
        }
    }

    private func enableSettings() async {
        guard mayEnableSettings, !enablingSettings else { return }
        enablingSettings = true
        defer { enablingSettings = false }
        do {
            let result = try await IskraXGroupWire.send(.init(command: "enable_settings_sync", room: presentation.room.id), via: account)
            guard result.settingsRoom == presentation.room.id else { throw IskraXGroupWire.Failure.invalid }
            onEnableSettings()
        } catch { settingsFailed = true }
    }
}

private struct IskraXDirectSettingsSection: View {
    typealias Wire = IskraXGroupWire

    let account: IskraXAccountClient
    let room: Wire.Room
    let updated: (Wire.Room, [Wire.Line]?) -> Void
    @State private var policy: Wire.Direct?
    @State private var busy = false
    @State private var confirmingBlock = false
    @State private var failed = false

    var body: some View {
        if let direct = policy ?? room.direct {
            Section {
                LabeledContent(IskraXGroupStrings.text("Account fingerprint")) {
                    Text(String(direct.peer.prefix(12))).font(.caption.monospaced()).accessibilityLabel(direct.peer)
                }
                Toggle(IskraXGroupStrings.text("Allow read receipts"), isOn: Binding(get: { direct.receipts }, set: { enabled in
                    Task { await change(.init(command: "set_direct_receipts", room: room.id, enabled: enabled)) }
                }))
                .disabled(direct.blocked || !direct.hasPeer)
                Button(IskraXGroupStrings.text(direct.blocked ? "Unblock contact" : "Block contact"),
                       role: direct.blocked ? nil : .destructive) {
                    if direct.blocked { Task { await change(.init(command: "block_direct_contact", room: room.id, blocked: false)) } }
                    else { confirmingBlock = true }
                }
            } footer: {
                Text(IskraXGroupStrings.text("Choose when to send an encrypted read receipt from a message menu."))
            }
            .disabled(busy)
            .confirmationDialog(IskraXGroupStrings.text("Block this contact?"), isPresented: $confirmingBlock, titleVisibility: .visible) {
                Button(IskraXGroupStrings.text("Block contact"), role: .destructive) {
                    Task { await change(.init(command: "block_direct_contact", room: room.id, blocked: true)) }
                }
                Button(String(app: Strings.Folders.cancel), role: .cancel) {}
            } message: {
                Text(IskraXGroupStrings.text("Sending and synchronization will pause for this chat."))
            }
            .alert(String(app: Strings.Problem.title), isPresented: $failed) {
                Button(String(app: Strings.Problem.ok), role: .cancel) {}
            }
        }
    }

    private func change(_ request: Wire.Request) async {
        guard !busy, let current = policy ?? room.direct else { return }
        busy = true
        defer { busy = false }
        do {
            let result = try await Wire.send(request, via: account)
            guard let updatedRoom = result.room, updatedRoom.id == room.id, let next = updatedRoom.direct,
                  next.peer == current.peer, request.enabled.map({ $0 == next.receipts }) != false,
                  request.blocked.map({ $0 == next.blocked }) != false else { throw Wire.Failure.invalid }
            policy = next
            updated(updatedRoom, nil)
            let timeline = try await Wire.send(.init(command: "timeline", room: room.id), via: account)
            updated(updatedRoom, timeline.messages)
        } catch is CancellationError {
        } catch { failed = true }
    }
}

private struct IskraXGroupRosterSection: View {
    typealias Wire = IskraXGroupWire

    let account: IskraXAccountClient
    let room: Wire.Room
    let updated: (Wire.Room, [Wire.Line], Wire.SyncReport) -> Void
    @State private var roster: Wire.Roster?
    @State private var removeTarget: Wire.Member?
    @State private var confirmingRemoval = false
    @State private var busy = false
    @State private var failed = false
    @State private var status: Wire.SyncReport.Status?

    var body: some View {
        Section(IskraXGroupStrings.text("Group members")) {
            if let roster {
                ForEach(roster.members) { member in
                    HStack {
                        memberDetails(member)
                        if roster.mayRemove(member) {
                            Spacer(minLength: Theme.Spacing.close)
                            Button(role: .destructive) {
                                removeTarget = member
                                confirmingRemoval = true
                            } label: {
                                Image(systemName: "person.badge.minus")
                                    .accessibilityLabel(IskraXGroupStrings.text("Remove device from group"))
                            }
                            .buttonStyle(.borderless)
                        }
                    }
                }
                Button(IskraXGroupStrings.text("Update group keys")) { Task { await change() } }
                if let status, status != .synchronized {
                    Text(Wire.SyncReport(published: 0, received: 0, queued: 0, status: status).heading)
                        .foregroundStyle(.secondary)
                }
            }
            if busy { ProgressView() }
        }
        .disabled(busy)
        .task(id: room.epoch) { await load() }
        .alert(IskraXGroupStrings.text("Remove device from group?"), isPresented: $confirmingRemoval, presenting: removeTarget) { member in
            Button(IskraXGroupStrings.text("Remove device from group"), role: .destructive) { Task { await change(removing: member) } }
            Button(String(app: Strings.Folders.cancel), role: .cancel) {}
        } message: { member in
            Text(member.device).monospaced()
        }
        .alert(String(app: Strings.Problem.title), isPresented: $failed) {
            Button(String(app: Strings.Room.tryAgain)) { Task { await load() } }
            Button(String(app: Strings.Folders.cancel), role: .cancel) {}
        }
    }

    private func memberDetails(_ member: Wire.Member) -> some View {
        VStack(alignment: .leading, spacing: Theme.Spacing.tight) {
            if member.local { Text(IskraXGroupStrings.text("This device")).font(.headline) }
            if member.owner { Text(IskraXGroupStrings.text("Group owner")).font(.caption).foregroundStyle(.secondary) }
            LabeledContent(IskraXGroupStrings.text("Account fingerprint")) {
                Text(String(member.account.prefix(12))).font(.caption.monospaced()).accessibilityLabel(member.account)
            }
            LabeledContent(IskraXGroupStrings.text("Device fingerprint")) {
                Text(String(member.device.prefix(12))).font(.caption.monospaced()).accessibilityLabel(member.device)
            }
        }
    }

    private func read() async throws -> Wire.Roster {
        try await Wire.Roster(Wire.send(.init(command: "group_members", room: room.id), via: account))
    }

    private func load() async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        do { roster = try await read() }
        catch is CancellationError {}
        catch {
            roster = nil
            failed = true
        }
    }

    private func change(removing member: Wire.Member? = nil) async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        do {
            let current = try await read()
            if let member, !current.mayRemove(member) {
                roster = current
                throw Wire.Failure.rejected
            }
            let command = member == nil ? "rekey_group" : "remove_group_member"
            let request = Wire.Request(command: command, room: room.id, account: member?.account, device: member?.device)
            let response = try await Wire.send(request, via: account)
            guard let result = response.room, result.id == room.id, result.epoch >= room.epoch,
                  let messages = response.messages, let report = response.sync,
                  report.published >= 0, report.received >= 0, report.queued >= 0 else { throw Wire.Failure.invalid }
            status = report.status
            roster = nil
            updated(result, messages, report)
            if result.status == .active { roster = try await read() }
        } catch is CancellationError {} catch { failed = true }
    }
}
#endif
