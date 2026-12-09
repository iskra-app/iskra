#if DEBUG || ISKRA_X_STANDALONE
#if !ISKRA_X_STANDALONE
import IskraCore
#endif
import IskraDesign
import SwiftUI

enum IskraXClassicStrings {
    static func text(_ key: String.LocalizationValue) -> String {
        String(localized: key, table: "IskraXChats", bundle: .module)
    }
}

struct IskraXClassicChatView: View {
    typealias Wire = IskraXClassicWire

    private enum Pending: Identifiable {
        case open(URL)
        case create(title: String, peer: String)
        case join(Wire.Invitation)

        var id: String {
            switch self {
            case .open: "open"
            case .create: "create"
            case let .join(invitation): invitation.id
            }
        }
    }

    let account: IskraXAccountClient

    @State private var relay = ""
    @State private var opened = false
    @State private var rooms: [Wire.Room] = []
    @State private var selected: Wire.Room?
    @State private var invitations: [Wire.Invitation] = []
    @State private var joined: Set<String> = []
    @State private var busy = false
    @State private var failed = false
    @State private var offline = false
    @State private var pending: Pending?
    @State private var composingRoom = false
    @State private var title = ""
    @State private var peer = ""
    @State private var createAttempt: (title: String, peer: String, operation: String)?

    var body: some View {
        Group {
            if opened { roomList } else { configuration }
        }
        .navigationTitle(IskraXClassicStrings.text("Compatible Marmot chats"))
        .toolbarTitleDisplayMode(.inline)
        .navigationDestination(item: $selected) { room in
            IskraXClassicConversation(account: account, room: room)
        }
        .confirmationDialog(IskraXClassicStrings.text("Use compatible Marmot?"),
                            isPresented: Binding(get: { pending != nil }, set: { if !$0 { pending = nil } }),
                            titleVisibility: .visible, presenting: pending) { selection in
            Button(IskraXClassicStrings.text("Continue with Marmot")) {
                pending = nil
                Task { await run { try await confirm(selection) } }
            }
            Button(String(app: Strings.Folders.cancel), role: .cancel) { pending = nil }
        } message: { _ in
            Text(IskraXClassicStrings.text("Compatible Marmot uses end-to-end encryption without post-quantum protection."))
        }
        .alert(String(app: Strings.Problem.title), isPresented: $failed) {
            Button(String(app: Strings.Problem.ok), role: .cancel) {}
        }
        .onDisappear {
            if selected == nil { Task { await account.closeClassic() } }
        }
    }

    private var configuration: some View {
        Form {
            Section {
                TextField(IskraXClassicStrings.text("Marmot relay URL"), text: $relay)
                Button(IskraXClassicStrings.text("Open compatible chats")) {
                    if let url = Wire.relay(relay) { pending = .open(url) }
                }
                .disabled(busy || Wire.relay(relay) == nil)
            }
        }
        .formStyle(.groupedRows)
    }

    private var roomList: some View {
        List {
            Section {
                ForEach(rooms) { room in
                    Button { selected = room } label: {
                        RoomRow(room: RoomSummary(id: room.id, name: room.title, kind: .direct, privacy: .protected))
                    }
                    .buttonStyle(.plain)
                    .disabled(busy)
                }
            }
            Section {
                Button(String(app: Strings.RoomList.newChat)) { composingRoom.toggle() }
                if composingRoom {
                    TextField(IskraXClassicStrings.text("Chat name"), text: $title)
                    TextField(IskraXClassicStrings.text("Nostr public key"), text: $peer)
                    Button(String(app: Strings.Folders.add)) {
                        guard let peer = Wire.publicKey(peer) else { return }
                        pending = .create(title: title.trimmingCharacters(in: .whitespacesAndNewlines), peer: peer)
                    }
                    .disabled(title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || Wire.publicKey(peer) == nil)
                }
                Button(IskraXClassicStrings.text("Publish invitation key")) {
                    Task {
                        await run {
                            let reply = try await Wire.send(.init(command: "publish_key_package"), via: account,
                                                            expecting: "key_package")
                            offline = reply.offline == true
                        }
                    }
                }
                Button(IskraXClassicStrings.text("Find Marmot invitations")) {
                    Task {
                        await run {
                            let reply = try await Wire.send(.init(command: "invitations"), via: account, expecting: "invitations")
                            guard let found = reply.invitations else { throw Wire.Failure.invalid }
                            invitations = found.filter { !joined.contains($0.id) }
                            offline = false
                        }
                    }
                }
            }
            .disabled(busy)
            if !invitations.isEmpty {
                Section(IskraXClassicStrings.text("Marmot invitations")) {
                    ForEach(invitations) { invitation in
                        Button { pending = .join(invitation) } label: {
                            Label(Wire.npub(invitation.inviter), systemImage: "envelope")
                                .lineLimit(1)
                                .truncationMode(.middle)
                        }
                        .disabled(busy)
                    }
                }
            }
            if offline { Label(String(app: Strings.Connection.offline), systemImage: "wifi.slash") }
        }
        .roomListStyle(nativeSidebar: false)
    }

    private func confirm(_ selection: Pending) async throws {
        let consent = Wire.Profile.marmotClassic.rawValue
        switch selection {
        case let .open(url):
            try await account.openClassic(relay: url)
            try await loadRooms()
            opened = true
        case let .create(title, peer):
            let operation: String
            if let attempt = createAttempt, attempt.title == title, attempt.peer == peer {
                operation = attempt.operation
            } else {
                operation = try IskraXNativeConversationClient.nonce()
                createAttempt = (title, peer, operation)
            }
            let reply = try await Wire.send(.init(command: "create", operation: operation, title: title,
                                                 peers: [peer], consent: consent), via: account, expecting: "room")
            try await loadRooms()
            guard let room = rooms.first(where: { $0.id == reply.room }) else { throw Wire.Failure.invalid }
            createAttempt = nil
            composingRoom = false
            offline = reply.offline == true
            selected = room
        case let .join(invitation):
            let reply = try await Wire.send(.init(command: "join", consent: consent, eventId: invitation.id,
                                                 inviter: invitation.inviter), via: account, expecting: "room")
            try await loadRooms()
            guard let room = rooms.first(where: { $0.id == reply.room }) else { throw Wire.Failure.invalid }
            joined.insert(invitation.id)
            invitations.removeAll { $0.id == invitation.id }
            selected = room
        }
    }

    private func loadRooms() async throws {
        let reply = try await Wire.send(.init(command: "snapshot"), via: account, expecting: "snapshot")
        guard let rooms = reply.rooms else { throw Wire.Failure.invalid }
        self.rooms = rooms
    }

    private func run(_ operation: () async throws -> Void) async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        do { try await operation() }
        catch is CancellationError {}
        catch { failed = true }
    }
}

private struct IskraXClassicConversation: View {
    typealias Wire = IskraXClassicWire
    let account: IskraXAccountClient
    let room: Wire.Room

    @State private var rows: [Wire.Line] = []
    @State private var draft = ""
    @State private var attempt: (text: String, operation: String)?
    @State private var busy = false
    @State private var failed = false
    @State private var offline = false
    @State private var showingMode = false

    var body: some View {
        ScrollView {
            LazyVStack(spacing: 0) {
                ForEach(rows) { row in
                    #if ISKRA_X_STANDALONE
                    IskraXTextMessageRow(message: row.message, isOneToOne: true)
                    #else
                    MessageRow(message: row.message, isOneToOne: true,
                               handlers: MessageHandlers(supportedActions: [], allowsReply: false))
                    #endif
                }
            }
            .padding(.horizontal, Theme.Spacing.roomy)
            .padding(.vertical, Theme.Spacing.close)
        }
        .defaultScrollAnchor(.bottom)
        #if !ISKRA_X_STANDALONE
        .messageMenuLayer()
        #endif
        .safeAreaInset(edge: .bottom) {
            #if ISKRA_X_STANDALONE
            IskraXTextComposer(draft: $draft, onSend: { Task { await send() } })
                .disabled(busy)
            #else
            MessageComposer(draft: $draft, onSend: { Task { await send() } },
                            onChoosePhoto: {}, onChooseFile: {}, textOnly: true)
                .disabled(busy)
            #endif
        }
        .navigationTitle(room.title)
        .chatWallpaper()
        .toolbarTitleDisplayMode(.inline)
        .toolbar {
            #if ISKRA_X_STANDALONE
            IskraXRoomIdentityToolbar(name: room.title, subtitle: IskraXClassicStrings.text("Compatible Marmot")) {
                showingMode = true
            }
            #else
            ToolbarItem(placement: .principal) {
                RoomTitle(name: room.title, privacy: .protected, subtitle: IskraXClassicStrings.text("Compatible Marmot")) {
                    showingMode = true
                }
            }
            #endif
            ToolbarItem(placement: .primaryAction) {
                Button { Task { await run { try await refresh(sync: true) } } } label: {
                    Image(systemName: offline ? "wifi.slash" : "arrow.clockwise")
                }
                .accessibilityLabel(Text(Strings.Room.tryAgain))
                .disabled(busy)
            }
        }
        .task { await run { try await refresh(sync: false) } }
        .refreshable { await run { try await refresh(sync: true) } }
        .alert(String(app: Strings.Problem.title), isPresented: $failed) {
            Button(String(app: Strings.Problem.ok), role: .cancel) {}
        }
        .alert(IskraXClassicStrings.text("Compatible Marmot"), isPresented: $showingMode) {
            Button(String(app: Strings.Problem.ok), role: .cancel) {}
        } message: {
            Text(IskraXClassicStrings.text("Compatible Marmot uses end-to-end encryption without post-quantum protection."))
        }
    }

    private func refresh(sync: Bool) async throws {
        let result = try await Wire.send(.init(command: sync ? "sync" : "snapshot", room: room.id), via: account,
                                         expecting: "snapshot")
        guard result.rooms?.contains(room) == true, let messages = result.messages,
              messages.allSatisfy({ $0.room == room.id }) else { throw Wire.Failure.invalid }
        rows = messages
        if sync { offline = result.offline == true }
    }

    private func send() async {
        let text = draft
        guard !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
        await run {
            let operation: String
            if let attempt, attempt.text.utf8.elementsEqual(text.utf8) { operation = attempt.operation }
            else {
                operation = try IskraXNativeConversationClient.nonce()
                attempt = (text, operation)
            }
            _ = try await Wire.send(.init(command: "send", room: room.id, operation: operation, text: text),
                                    via: account, expecting: "accepted")
            attempt = nil
            if draft.utf8.elementsEqual(text.utf8) { draft = "" }
            try await refresh(sync: false)
            try await refresh(sync: true)
        }
    }

    private func run(_ operation: () async throws -> Void) async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        do { try await operation() }
        catch is CancellationError {}
        catch { failed = true }
    }
}
#endif
