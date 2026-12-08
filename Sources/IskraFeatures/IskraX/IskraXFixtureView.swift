#if DEBUG
import SwiftUI
import IskraCore
import IskraDesign

/// An opt-in test screen built from the same chat components as the Matrix session.
struct IskraXFixtureView: View {
    typealias Reply = IskraXFixtureClient.Reply

    @State private var client: IskraXFixtureClient?
    @State private var rooms: [Reply.Room] = []
    @State private var messages: [Reply.OtherMessage] = []
    @State private var selected: String?
    @State private var draft = ""
    @State private var offline = false
    @State private var failed = false
    @State private var sending = false
    @AppStorage(BetaFeatures.nativeSidebarKey) private var prefersNativeSidebar = BetaFeatures.nativeSidebarByDefault
    @Environment(\.horizontalSizeClass) private var sizeClass

    private var compact: Bool {
        #if os(macOS)
        false
        #else
        sizeClass == .compact
        #endif
    }

    private var nativeSidebar: Bool {
        BetaFeatures.hasAnything && !compact && prefersNativeSidebar
    }

    private var compactRow: Bool {
        #if os(macOS)
        true
        #else
        nativeSidebar
        #endif
    }

    var body: some View {
        NavigationSplitView {
            List(selection: $selected) {
                ForEach(rooms) { room in
                    RoomRow(room: summary(room), compact: compactRow).tag(room.id)
                        .sidebarRowInsets(on: nativeSidebar)
                }
            }
            .roomListStyle(nativeSidebar: nativeSidebar)
            .navigationTitle(Text(Strings.RoomList.title))
            .toolbar {
                ToolbarItem(placement: .primaryAction) {
                    Button { Task { await toggleConnection() } } label: {
                        Image(systemName: offline ? "wifi.slash" : "wifi")
                    }
                    .accessibilityLabel(Text(Strings.Connection.title))
                    .accessibilityValue(Text(offline ? Strings.Connection.offline : Strings.Presence.online))
                }
            }
            #if os(macOS)
            .navigationSplitViewColumnWidth(Theme.Size.sideColumn)
            .frame(minHeight: Theme.Size.columnMinimumHeight)
            #endif
        } detail: {
            NavigationStack {
                if let room = rooms.first(where: { $0.id == selected }) {
                    conversation(room)
                } else {
                    BlinkingSpark()
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                        .accessibilityLabel(Text(Strings.Room.noRoomSelectedTitle))
                }
            }
        }
        .task { await run() }
        .onChange(of: selected) { _, _ in
            messages = []
            draft = ""
            Task { await refresh() }
        }
        .alert(String(app: Strings.Problem.title), isPresented: $failed) {
            Button(String(app: Strings.Room.tryAgain)) { Task { await refresh() } }
        }
    }

    private func conversation(_ room: Reply.Room) -> some View {
        ScrollView {
            LazyVStack(spacing: 0) {
                ForEach(messages) { line in
                    MessageRow(message: message(line), isOneToOne: true,
                               handlers: MessageHandlers(onRetry: { Task { await retry(line) } }))
                }
            }
            .padding(.horizontal, Theme.Spacing.roomy)
            .padding(.vertical, Theme.Spacing.close)
        }
        .defaultScrollAnchor(.bottom)
        .safeAreaInset(edge: .bottom) {
            MessageComposer(draft: $draft, onSend: { Task { await send(in: room.id) } },
                            onChoosePhoto: {}, onChooseFile: {}, textOnly: true)
        }
        .navigationTitle(room.name)
        #if os(macOS)
        .frame(minWidth: Theme.Size.conversationMinimum.width)
        .toolbar(removing: .title)
        #else
        .navigationBarTitleDisplayMode(.inline)
        #endif
        .toolbar {
            if compact {
                ToolbarItem(placement: .principal) { RoomTitle(name: room.name, privacy: .protected, subtitle: nil) {} }
                    .outsideToolbarGlass()
            } else {
                ToolbarItem(placement: .navigation) {
                    RoomHeader(name: room.name, avatarURL: nil, avatarSeed: room.id, privacy: .protected, subtitle: nil) {}
                }
                .outsideToolbarGlass()
            }
        }
        .id(room.id)
    }

    private func run() async {
        do {
            let opened = try IskraXFixtureClient()
            try await opened.open()
            client = opened
            await refresh()
            if CommandLine.arguments.contains("--probe-iskra-x") {
                try await probe(opened)
                probeOutput("Iskra X fixture: queued, acknowledged, received and reopened")
                if !CommandLine.arguments.contains("--keep-iskra-x-window") {
                    await opened.close()
                    exit(0)
                }
            }
            while !Task.isCancelled {
                try await Task.sleep(for: .seconds(1))
                await refresh()
            }
        } catch is CancellationError {
            await client?.close()
            client = nil
        } catch {
            if CommandLine.arguments.contains("--probe-iskra-x") {
                let code = error as NSError
                probeOutput("Iskra X fixture: verification failed (\(code.domain) \(code.code))")
                exit(1)
            }
            failed = true
        }
    }

    private func probeOutput(_ line: String) {
        FileHandle.standardOutput.write(Data((line + "\n").utf8))
    }

    private func refresh() async {
        guard let client else { return }
        let room = selected
        do {
            let snapshot = try await client.request(.tick(room: room))
            rooms = snapshot.rooms ?? []
            offline = snapshot.offline ?? false
            if selected == room { messages = snapshot.messages ?? [] }
        } catch is CancellationError {
        } catch {
            failed = true
        }
    }

    private func send(in room: String) async {
        guard let client, !sending else { return }
        let text = draft
        sending = true
        defer { sending = false }
        do {
            _ = try await client.request(.send(room: room, operation: UUID().uuidString, text: text))
            if draft == text, selected == room { draft = "" }
            await refresh()
        } catch { failed = true }
    }

    private func toggleConnection() async {
        do {
            _ = try await client?.request(.offline(!offline))
            await refresh()
        } catch { failed = true }
    }

    private func retry(_ line: Reply.OtherMessage) async {
        do {
            _ = try await client?.request(.retry(line.id))
            await refresh()
        } catch { failed = true }
    }

    private func probe(_ client: IskraXFixtureClient) async throws {
        guard let room = rooms.first else { throw IskraXFixtureClient.Failure.invalidResponse }
        selected = room.id
        let operation = UUID().uuidString
        _ = try await client.request(.offline(true))
        _ = try await client.request(.send(room: room.id, operation: operation, text: "Iskra X fixture probe"))
        let queued = try await client.request(.tick(room: room.id))
        guard queued.messages?.first(where: { $0.id == operation })?.delivery == .queued else {
            throw IskraXFixtureClient.Failure.invalidResponse
        }
        await client.close()
        try await client.open()
        let delivered = try await client.request(.tick(room: room.id))
        guard delivered.messages?.first(where: { $0.id == operation })?.delivery == .sent,
              delivered.messages?.contains(where: { $0.id == "remote-reply-\(operation)" }) == true else {
            throw IskraXFixtureClient.Failure.invalidResponse
        }
        await refresh()
    }

    private func summary(_ room: Reply.Room) -> RoomSummary {
        RoomSummary(id: room.id, name: room.name, privacy: .protected,
                    lastMessage: room.lastMessage?.text, lastActivity: room.lastMessage.map(date))
    }

    private func date(_ line: Reply.OtherMessage) -> Date {
        Date(timeIntervalSince1970: Double(line.timestampMs) / 1_000)
    }

    private func message(_ line: Reply.OtherMessage) -> Message {
        let delivery: DeliveryStatus? = switch line.delivery {
        case .incoming: nil
        case .queued: .sending
        case .sent: .sent
        case .failed: .failed(.server)
        }
        return Message(id: line.id, kind: .text(line.text),
                       senderID: delivery == nil ? "fixture-peer" : "fixture-local",
                       senderName: "Iskra X", senderAvatarURL: nil, isOwn: delivery != nil,
                       timestamp: date(line), delivery: delivery, isEdited: false, reactions: [])
    }
}
#endif
