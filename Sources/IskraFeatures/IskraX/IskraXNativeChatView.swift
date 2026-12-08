#if DEBUG
import IskraCore
import IskraDesign
import SwiftUI

/// Isolated synthetic conversations. The SDK supplies verified state and delivery evidence.
struct IskraXNativeChatView: View {
    private typealias Client = IskraXNativeConversationClient
    private typealias Snapshot = Client.Snapshot
    private typealias SearchHit = Snapshot.SearchHit

    private struct Attempt {
        let operation: Client.Mutation
        let nonce: String
    }

    private struct Edit: Equatable {
        let message: Message
        var text: String
    }

    private struct Jump: Equatable {
        let target: SearchHit.ID
        let token = UUID()
    }

    @State private var client: Client?
    @State private var rooms: [Snapshot.Room] = []
    @State private var lines: [Snapshot.Line] = []
    @State private var selected: String?
    @State private var loadedRoom: String?
    @State private var drafts: [String: IskraXNativeDraft] = [:]
    @State private var draftWriters: [String: Task<Void, Never>] = [:]
    @State private var draftPreferencesAvailable = false
    @State private var archivedList = false
    @State private var editingPreferences: Set<String> = []
    @State private var organizationAvailable = false
    @State private var organization: Client.Organization?
    @State private var organizationPage: IskraXNativeOrganizationPage?
    @State private var organizationBusy = false
    @State private var organizationRevision: UInt64 = 0
    @State private var organizationRequest: UInt64 = 0
    @State private var favoritesCurrent = false
    @State private var folderSelection = ""
    @State private var requestsAvailable = false
    @State private var contacts: [String: Client.Contact] = [:]
    @State private var contactPage: Snapshot.Room?
    @State private var contactWrites: Set<String> = []
    @State private var composeTask: Task<Void, Never>?
    @State private var replies: [String: String] = [:]
    @State private var edits: [String: Edit] = [:]
    @State private var attempts: [String: Attempt] = [:]
    @State private var supportedActions: Set<MessageHandlers.Action> = []
    @State private var searchAvailable = false
    @State private var search = IskraXNativeSearchState()
    @State private var jump: Jump?
    @State private var highlighted: SearchHit.ID?
    @AccessibilityFocusState private var accessibleMessage: SearchHit.ID?
    @State private var offline = false
    @State private var mutating = false
    @State private var changingConnection = false
    @State private var connecting = false
    @State private var snapshotRequest = 0
    @State private var failed = false

    @AppStorage(BetaFeatures.nativeSidebarKey) private var prefersNativeSidebar = BetaFeatures.nativeSidebarByDefault
    @Environment(\.horizontalSizeClass) private var sizeClass

    private var compact: Bool {
        #if os(macOS)
        false
        #else
        sizeClass == .compact
        #endif
    }

    private var nativeSidebar: Bool { BetaFeatures.hasAnything && !compact && prefersNativeSidebar }

    private var compactRow: Bool {
        #if os(macOS)
        true
        #else
        nativeSidebar
        #endif
    }

    var body: some View {
        let searchRequest = searchAvailable ? search.request : nil
        let draftRoom = draftPreferencesAvailable ? selected : nil
        let preferenceRooms = draftPreferencesAvailable ? rooms.map(\.id) : []
        let organizationVersion = organizationAvailable ? organizationRevision : nil
        let contactRoom = requestsAvailable ? selected : nil
        NavigationSplitView {
            sidebar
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
        .messageMenuLayer()
        .task { await open() }
        .task(id: searchRequest) {
            if let searchRequest { await runSearch(searchRequest) }
        }
        .task(id: draftRoom) {
            if let draftRoom { await restoreDraft(in: draftRoom) }
        }
        .task(id: preferenceRooms) {
            for room in preferenceRooms {
                guard !Task.isCancelled else { break }
                await restoreDraft(in: room)
            }
        }
        .task(id: organizationVersion) {
            if organizationVersion != nil { await readOrganization() }
        }
        .task(id: contactRoom) {
            if let contactRoom { await loadContact(in: contactRoom) }
        }
        .pageSheet(item: $organizationPage) { page in
            IskraXNativeOrganizationView(page: page, organization: organization, favorites: favoriteHits,
                                         rooms: rooms.map(summary), busy: organizationBusy,
                                         onMutation: { change in Task { await readOrganization(change: change) } },
                                         onCreate: { name in Task { await createFolder(name) } },
                                         onOpen: { hit in Task { await openFavorite(hit) } })
        }
        .pageSheet(item: $contactPage) { room in
            if let contact = contacts[room.id] {
                IskraXNativeContactView(title: room.name, contact: contact, busy: contactWrites.contains(room.id)) { change in
                    Task { await loadContact(in: room.id, change: change) }
                }
            }
        }
        .onChange(of: selected) { _, room in
            if jump?.target.room != room { jump = nil }
            if highlighted?.room != room { highlighted = nil }
            if contactPage?.id != room { contactPage = nil }
            guard loadedRoom != room else { return }
            lines = []
            loadedRoom = nil
            Task { await refresh(drive: false) }
        }
        .alert(String(app: Strings.Problem.title), isPresented: $failed) {
            Button(String(app: Strings.Room.tryAgain)) {
                Task {
                    if client == nil {
                        await connect()
                    } else {
                        if let selected {
                            await restoreDraft(in: selected)
                            if requestsAvailable { await loadContact(in: selected) }
                        }
                        await refresh(drive: true)
                    }
                }
            }
        }
    }

    @ViewBuilder
    private var sidebar: some View {
        if searchAvailable {
            roomList.roomListSearch(text: $search.text, nativeSidebar: nativeSidebar)
        } else {
            roomList
        }
    }

    private var roomList: some View {
        List(selection: $selected) {
            if search.request != nil {
                searchResults
            } else {
                if archivedList || rooms.contains(where: { drafts[$0.id]?.stored?.archived == true }) { archiveEntry }
                ForEach(visibleRooms) { room in roomRow(room) }
            }
        }
        .roomListStyle(nativeSidebar: nativeSidebar)
        .navigationTitle(Text("Test conversations", tableName: "IskraXChats", bundle: .module))
        .scrollDismissesKeyboard(.immediately)
        .safeAreaInset(edge: .top) {
            if !archiveOrSearch, !folders.isEmpty {
                let summaries = rooms.map(summary)
                FolderTabs(folders: folders, rooms: summaries.filter { !$0.isArchived },
                           archived: summaries.filter(\.isArchived), selection: $folderSelection,
                           onEdit: { organizationPage = .folders })
            }
        }
        .overlay {
            if case let .matches(hits) = search.result, hits.isEmpty {
                ContentUnavailableView.search(text: search.text)
            } else if search.result == .failure {
                ContentUnavailableView(String(app: Strings.Problem.title), systemImage: "magnifyingglass")
            } else if search.request == nil, archivedList, visibleRooms.isEmpty {
                ContentUnavailableView(String(app: Strings.RoomList.Archive.emptyTitle), systemImage: "archivebox",
                                       description: Text(Strings.RoomList.Archive.emptyMessage))
            } else if search.request == nil, !folderSelection.isEmpty, visibleRooms.isEmpty {
                ContentUnavailableView(String(app: Strings.Folders.emptyTitle), systemImage: "folder",
                                       description: Text(Strings.Folders.emptyMessage))
            }
        }
        .toolbar {
            if organizationAvailable {
                ToolbarItem(placement: .primaryAction) { organizationMenu }
            }
            ToolbarItem(placement: .primaryAction) {
                Button { Task { await toggleConnection() } } label: {
                    Image(systemName: offline ? "wifi.slash" : "wifi")
                }
                .accessibilityLabel(Text(Strings.Connection.title))
                .accessibilityValue(Text(offline ? Strings.Connection.offline : Strings.Presence.online))
                .disabled(client == nil || changingConnection)
            }
        }
    }

    private var visibleRooms: [Snapshot.Room] {
        let folder = archivedList ? nil : folders.first(where: { $0.id == folderSelection })
        let visible = rooms.filter { room in
            (drafts[room.id]?.stored?.archived == true) == archivedList && (folder?.included.contains(room.id) ?? true)
        }
        return visible.enumerated().sorted { left, right in
            let l = drafts[left.element.id]?.stored?.pinOrder ?? UInt32.max
            let r = drafts[right.element.id]?.stored?.pinOrder ?? UInt32.max
            return (l, left.offset) < (r, right.offset)
        }.map(\.element)
    }

    private var archiveOrSearch: Bool { archivedList || search.request != nil }

    private var folders: [ChatFolder] {
        (organization?.folders ?? []).map { ChatFolder(id: $0.id, name: $0.name, included: $0.rooms) }
    }

    private var favoriteHits: [SearchHit] { favoritesCurrent ? organization?.favorites ?? [] : [] }

    private var organizationMenu: some View {
        Menu {
            Button { organizationPage = .folders } label: { Label(String(app: Strings.Folders.title), systemImage: "folder") }
            Button { organizationPage = .favorites } label: {
                Label { Text(IskraXNativeOrganizationStrings.favorites) } icon: { Image(systemName: "star") }
            }
        } label: {
            Image(systemName: "ellipsis.circle")
                .accessibilityLabel(Text(Strings.Folders.title))
        }
    }

    private func summary(_ room: Snapshot.Room) -> RoomSummary {
        IskraXNativeProjection.summary(room, draft: drafts[room.id]?.text, preferences: drafts[room.id]?.stored)
    }

    private var archiveEntry: some View {
        Button {
            archivedList.toggle()
            if let selected, (drafts[selected]?.stored?.archived == true) != archivedList { self.selected = nil }
        } label: {
            Label(String(app: Strings.RoomList.Archive.title), systemImage: archivedList ? "chevron.backward" : "archivebox")
                .font(.subheadline.weight(.medium))
                .foregroundStyle(.secondary)
                .frame(maxWidth: .infinity, alignment: .leading)
                .contentShape(.rect)
        }
        .buttonStyle(.plain)
        .listRowSeparator(.hidden, edges: .top)
    }

    private func roomRow(_ value: Snapshot.Room) -> some View {
        let preferences = drafts[value.id]?.stored
        let room = summary(value)
        let controls = preferences != nil && !editingPreferences.contains(room.id)
        return RoomRow(room: room, compact: compactRow)
            .tag(room.id)
            .sidebarRowInsets(on: nativeSidebar)
            .modifier(IskraXNativeRoomActions(room: room, enabled: controls, lastMessageID: value.lastMessage?.id) { change in
                Task { await updateRoomPreferences(room.id, change: change) }
            })
    }

    @ViewBuilder
    private var searchResults: some View {
        if case let .matches(hits) = search.result {
            ForEach(Array(hits.enumerated()), id: \.element.id) { index, hit in
                if let room = rooms.first(where: { $0.id == hit.room }) {
                    Button { Task { await openSearchHit(hit) } } label: {
                        VStack(alignment: .leading, spacing: Theme.Spacing.tight) {
                            Text(room.name)
                                .font(.subheadline.weight(.semibold))
                            Text(hit.text)
                                .font(.subheadline)
                                .foregroundStyle(.secondary)
                                .lineLimit(2)
                        }
                    }
                    .buttonStyle(.plain)
                    .separatorsBetweenRowsOnly(isFirst: index == 0, isLast: index == hits.count - 1)
                }
            }
        }
    }

    private func runSearch(_ request: IskraXNativeSearchState.Request) async {
        guard let client else { return }
        do {
            try await Task.sleep(for: .milliseconds(200))
            let matches = try await client.search(request.query)
            guard !Task.isCancelled else { return }
            let knownRooms = Set(rooms.map(\.id))
            search.finish(.matches(matches.filter { knownRooms.contains($0.room) }), for: request)
        } catch is CancellationError {
        } catch {
            if !Task.isCancelled { search.finish(.failure, for: request) }
        }
    }

    private func openSearchHit(_ hit: SearchHit) async {
        guard let client, let request = search.request,
              case let .matches(matches) = search.result, matches.contains(hit),
              rooms.contains(where: { $0.id == hit.room }) else { return }
        let previousRoom = selected
        do {
            let snapshot = try await client.timeline(room: hit.room)
            await restoreDraft(in: hit.room)
            guard !Task.isCancelled, search.request == request, selected == previousRoom else { return }
            guard snapshot.messages?.contains(where: { $0.id == hit.message && !$0.deleted }) == true else {
                search.invalidate()
                return
            }
            try present(hit, from: snapshot)
        } catch is CancellationError {
        } catch {
            if search.request == request { search.finish(.failure, for: request) }
        }
    }

    private func openFavorite(_ hit: SearchHit) async {
        guard let client, favoriteHits.contains(hit), rooms.contains(where: { $0.id == hit.room }) else { return }
        do {
            let snapshot = try await client.timeline(room: hit.room)
            await restoreDraft(in: hit.room)
            guard favoriteHits.contains(hit), organizationPage == .favorites else { return }
            guard snapshot.messages?.contains(where: { $0.id == hit.message && !$0.deleted }) == true else {
                await readOrganization()
                return
            }
            organizationPage = nil
            try present(hit, from: snapshot)
        } catch { failed = true }
    }

    private func present(_ hit: SearchHit, from snapshot: Snapshot) throws {
        snapshotRequest &+= 1
        archivedList = drafts[hit.room]?.stored?.archived == true
        if let folder = folders.first(where: { $0.id == folderSelection }), !folder.included.contains(hit.room) {
            folderSelection = ""
        }
        selected = hit.room
        try apply(snapshot, room: hit.room)
        jump = Jump(target: hit.id)
        search.text = ""
    }

    private func createFolder(_ name: String) async {
        do { await readOrganization(change: .createFolder(id: try Client.nonce(), name: name)) }
        catch { failed = true }
    }

    private func readOrganization(change: Client.OrganizationChange? = nil) async {
        guard let client, organizationAvailable else { return }
        if change != nil {
            guard !organizationBusy else { return }
            organizationBusy = true
        }
        defer { if change != nil { organizationBusy = false } }
        organizationRequest &+= 1
        let request = organizationRequest
        let revision = organizationRevision
        do {
            let latest = try await client.organization(change: change)
            guard !Task.isCancelled, request == organizationRequest, revision == organizationRevision else { return }
            organization = latest
            favoritesCurrent = true
            if !folderSelection.isEmpty, !latest.folders.contains(where: { $0.id == folderSelection }) {
                folderSelection = ""
            }
        } catch is CancellationError {
        } catch {
            if request == organizationRequest { failed = true }
        }
    }

    private func reveal(_ jump: Jump, scroll: ScrollViewProxy) async {
        await Task.yield()
        let target = jump.target
        guard !Task.isCancelled, self.jump == jump,
              currentMessage(target.message, in: target.room)?.isDeleted == false else { return }
        withAnimation(.smooth) { scroll.scrollTo(target.message, anchor: .center) }
        highlighted = target
        accessibleMessage = target
        try? await Task.sleep(for: .seconds(Theme.Timing.highlight))
        if !Task.isCancelled, self.jump == jump { highlighted = nil }
    }

    private func conversation(_ room: Snapshot.Room) -> some View {
        let profile = String(localized: "Native Iskra X profile", table: "IskraXChats", bundle: .module)
        let byID = Dictionary(lines.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        return ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(spacing: 0) {
                    ForEach(lines) { line in
                        let message = IskraXNativeProjection.message(line, quoted: line.replyTo.flatMap { byID[$0] })
                        let target = SearchHit.ID(room: room.id, message: line.id)
                        MessageRow(message: message, isOneToOne: true,
                                   handlers: handlers(for: message, line: line, in: room.id, scroll: proxy),
                                   isHighlighted: highlighted == target)
                            .accessibilityFocused($accessibleMessage, equals: target)
                            .id(line.id)
                    }
                }
                .padding(.horizontal, Theme.Spacing.roomy)
                .padding(.vertical, Theme.Spacing.close)
            }
            .defaultScrollAnchor(.bottom)
            .task(id: jump) {
                if let jump, jump.target.room == room.id { await reveal(jump, scroll: proxy) }
            }
        }
        .safeAreaInset(edge: .bottom) {
            composer(in: room.id)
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
                ToolbarItem(placement: .principal) {
                    RoomTitle(name: room.name, privacy: .protected, subtitle: profile) { openContact(room) }
                }
                .outsideToolbarGlass()
            } else {
                ToolbarItem(placement: .navigation) {
                    RoomHeader(name: room.name, avatarURL: nil, avatarSeed: room.id,
                               privacy: .protected, subtitle: profile) { openContact(room) }
                }
                .outsideToolbarGlass()
            }
        }
        .id(room.id)
    }

    @ViewBuilder
    private func composer(in room: String) -> some View {
        if requestsAvailable, let contact = contacts[room], contact.status != .accepted {
            IskraXNativeRequestFooter(status: contact.status, busy: contactWrites.contains(room)) { change in
                Task { await loadContact(in: room, change: change) }
            }
        } else {
            MessageComposer(draft: draft(for: room), context: context(in: room),
                            onCancelContext: { cancelContext(in: room) }, onSend: { beginSend(in: room) },
                            onChoosePhoto: {}, onChooseFile: {}, onEditLast: { editLast(in: room) }, textOnly: true)
                .disabled(client == nil || loadedRoom != room || !draftIsReady(in: room) || !canWrite(to: room))
        }
    }

    private func canWrite(to room: String) -> Bool {
        !requestsAvailable || (contacts[room]?.status == .accepted && !contactWrites.contains(room))
    }

    private func openContact(_ room: Snapshot.Room) {
        if requestsAvailable, contacts[room.id] != nil { contactPage = room }
    }

    private func loadContact(in room: String, change: Client.ContactChange? = nil) async {
        guard requestsAvailable, let client else { return }
        if change != nil {
            guard selected == room, contacts[room] != nil, contactWrites.insert(room).inserted else { return }
        }
        defer { if change != nil { contactWrites.remove(room) } }
        do {
            let latest = try await client.contact(room: room, change: change)
            guard !Task.isCancelled, selected == room else { return }
            if let previous = contacts[room], previous.peer != latest.peer { throw Client.Failure.invalidResponse }
            contacts[room] = latest
        } catch is CancellationError {
        } catch {
            if selected == room { failed = true }
        }
    }

    private func draft(for room: String) -> Binding<String> {
        Binding(get: { edits[room]?.text ?? drafts[room]?.text ?? "" }, set: { value in
            if edits[room] != nil {
                edits[room]?.text = value
            } else if draftIsReady(in: room) {
                drafts[room, default: IskraXNativeDraft()].replace(with: value)
                scheduleDraftWrite(in: room)
            }
        })
    }

    private func draftIsReady(in room: String) -> Bool {
        !draftPreferencesAvailable || drafts[room]?.isLoaded == true
    }

    private func restoreDraft(in room: String) async {
        guard let client, !draftIsReady(in: room) else { return }
        do {
            let stored = try await client.roomPreferences(room: room)
            guard !Task.isCancelled else { return }
            drafts[room, default: IskraXNativeDraft()].restore(stored)
        } catch is CancellationError {
        } catch {
            if !Task.isCancelled, room == selected { failed = true }
        }
    }

    private func scheduleDraftWrite(in room: String) {
        guard let client, draftPreferencesAvailable, draftWriters[room] == nil,
              drafts[room]?.pendingSave != nil else { return }
        draftWriters[room] = Task {
            await writeDraft(in: room, client: client)
            draftWriters[room] = nil
        }
    }

    private func writeDraft(in room: String, client: Client) async {
        var mayRetryConflict = true
        while let save = drafts[room]?.pendingSave {
            do {
                let result = try await client.updateRoomPreferences(room: room, revision: save.base.revision,
                                                                    change: .draft(save.text))
                drafts[room]?.saved(result)
                mayRetryConflict = true
            } catch Client.Failure.rejected("operation_conflict") {
                do {
                    let current = try await client.roomPreferences(room: room)
                    let conflicted = drafts[room]?.reconcile(current, for: save, mayRetry: mayRetryConflict) == true
                    if conflicted, selected == room { failed = true }
                    mayRetryConflict = false
                } catch {
                    drafts[room]?.block()
                    if selected == room { failed = true }
                }
            } catch {
                drafts[room]?.block(save)
                if selected == room { failed = true }
            }
        }
    }

    private func updateRoomPreferences(_ room: String, change: Client.PreferenceChange) async {
        guard let client, let base = drafts[room]?.stored, editingPreferences.insert(room).inserted else { return }
        defer { editingPreferences.remove(room) }
        do {
            let result: Client.RoomPreferences
            do {
                result = try await client.updateRoomPreferences(room: room, revision: base.revision, change: change)
            } catch Client.Failure.rejected("operation_conflict") {
                let latest = try await client.roomPreferences(room: room)
                drafts[room]?.observePreferences(latest)
                guard IskraXNativeRoomActions.canRebase(change, from: base, onto: latest) else {
                    failed = true
                    return
                }
                result = try await client.updateRoomPreferences(room: room, revision: latest.revision, change: change)
            }
            drafts[room]?.observePreferences(result)
            if case .archive = change, selected == room, (drafts[room]?.stored?.archived == true) != archivedList {
                selected = nil
            }
        } catch { failed = true }
    }

    private func context(in room: String) -> ComposerContext? {
        if let edit = edits[room] { return .editing(edit.message) }
        guard let id = replies[room], let line = lines.first(where: { $0.id == id && !$0.deleted }) else {
            return nil
        }
        return .replying(IskraXNativeProjection.message(line, quoted: nil))
    }

    private func cancelContext(in room: String) {
        if edits.removeValue(forKey: room) == nil { replies[room] = nil }
    }

    private func handlers(for message: Message, line: Snapshot.Line, in room: String,
                          scroll: ScrollViewProxy) -> MessageHandlers {
        MessageHandlers(onRetry: { Task { await retry(line, in: room) } },
                        onToggleReaction: { emoji in Task { await react(to: message.id, emoji: emoji, in: room) } },
                        onDelete: { Task { await delete(message.id, in: room) } },
                        onReply: {
                            edits[room] = nil
                            replies[room] = message.id
                        },
                        onEdit: { startEdit(message.id, in: room) },
                        favorite: favoriteAction(for: line, in: room),
                        onOpenReply: { target in
                            withAnimation(.smooth) { scroll.scrollTo(target, anchor: .center) }
                        },
                        supportedActions: canWrite(to: room) ? supportedActions : [], allowsReply: canWrite(to: room),
                        allowsRetry: canWrite(to: room))
    }

    private func favoriteAction(for line: Snapshot.Line, in room: String)
        -> (title: LocalizedStringResource, isSaved: Bool, toggle: () -> Void)? {
        guard organizationAvailable, favoritesCurrent, !organizationBusy, !line.deleted, line.text != nil else { return nil }
        let target = SearchHit.ID(room: room, message: line.id)
        let saved = favoriteHits.contains { $0.id == target }
        let title = saved ? IskraXNativeOrganizationStrings.remove : IskraXNativeOrganizationStrings.save
        return (title, saved, {
            Task {
                guard currentMessage(line.id, in: room)?.isDeleted == false, favoritesCurrent else { return }
                let present = !favoriteHits.contains { $0.id == target }
                await readOrganization(change: .setFavorite(room: room, id: line.id, present: present))
            }
        })
    }

    @discardableResult
    private func startEdit(_ id: String, in room: String) -> Bool {
        guard canWrite(to: room), supportedActions.contains(.edit), let message = currentMessage(id, in: room), message.canEdit,
              let text = message.editableText else { return false }
        edits[room] = Edit(message: message, text: text)
        return true
    }

    private func editLast(in room: String) -> Bool {
        guard context(in: room) == nil, let line = lines.last(where: \.outgoing) else { return false }
        return startEdit(line.id, in: room)
    }

    private func currentMessage(_ id: String, in room: String) -> Message? {
        guard selected == room, loadedRoom == room,
              let line = lines.first(where: { $0.id == id }) else { return nil }
        return IskraXNativeProjection.message(line, quoted: nil)
    }

    private func open() async {
        await connect()
        while !Task.isCancelled {
            do { try await Task.sleep(for: .seconds(1)) } catch { break }
            await refresh(drive: true, reportFailure: false)
        }
        await composeTask?.value
        for writer in Array(draftWriters.values) { await writer.value }
        await client?.close()
        client = nil
    }

    private func connect() async {
        guard client == nil, !connecting else { return }
        connecting = true
        defer { connecting = false }
        do {
            let opened = try Client()
            try await opened.open()
            if Task.isCancelled {
                await opened.close()
                return
            }
            client = opened
            await refresh(drive: false)
        } catch {
            if !Task.isCancelled { failed = true }
        }
    }

    private func refresh(drive: Bool, reportFailure: Bool = true) async {
        guard let client else { return }
        let room = selected
        snapshotRequest &+= 1
        let request = snapshotRequest
        do {
            let snapshot: Snapshot
            if let room {
                snapshot = drive && canWrite(to: room) ? try await client.refresh(room: room) : try await client.timeline(room: room)
            } else {
                snapshot = try await client.list()
            }
            if request == snapshotRequest { try apply(snapshot, room: room) }
        } catch is CancellationError {
        } catch {
            if reportFailure { failed = true }
        }
    }

    private func apply(_ snapshot: Snapshot, room: String?) throws {
        if let updated = snapshot.rooms {
            guard updated.allSatisfy({ $0.profile == "native" }) else { throw Client.Failure.invalidResponse }
            rooms = updated
        }
        if let actions = snapshot.actions {
            let available: [String: MessageHandlers.Action] = ["edit": .edit, "delete": .delete, "react": .react]
            supportedActions = Set(actions.compactMap { available[$0] })
            searchAvailable = actions.contains("search")
            draftPreferencesAvailable = actions.contains("room_preferences")
            organizationAvailable = actions.contains("organization")
            requestsAvailable = actions.contains("requests")
            if !searchAvailable { search.text = "" }
        }
        if let value = snapshot.offline { offline = value }
        if selected == room, let messages = snapshot.messages {
            if lines != messages {
                search.invalidate()
                if organizationAvailable {
                    favoritesCurrent = false
                    organizationRevision &+= 1
                }
            }
            lines = messages
            loadedRoom = room
        }
    }

    private func toggleConnection() async {
        guard let client, !changingConnection else { return }
        changingConnection = true
        defer { changingConnection = false }
        snapshotRequest &+= 1
        let request = snapshotRequest
        let room = selected
        do {
            let snapshot = try await client.setOffline(!offline)
            if request == snapshotRequest { try apply(snapshot, room: room) }
            await refresh(drive: true)
        } catch { failed = true }
    }

    private func beginSend(in room: String) {
        guard composeTask == nil else { return }
        composeTask = Task {
            await send(in: room)
            composeTask = nil
        }
    }

    private func send(in room: String) async {
        if let edit = edits[room] {
            await sendEdit(edit, in: room)
            return
        }
        guard loadedRoom == room, draftIsReady(in: room), let input = drafts[room]?.input,
              !input.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
        let replyTo = context(in: room)?.message.id
        // A disappearing reply target must never turn Send into a different operation.
        if replies[room] != nil && replyTo == nil {
            replies[room] = nil
            failed = true
            return
        }
        let sent = await perform(.send(text: input.text, replyTo: replyTo), in: room)
        if sent, drafts[room]?.isCurrent(input) == true, replies[room] == replyTo {
            drafts[room]?.clearAfterSend(input)
            replies[room] = nil
            scheduleDraftWrite(in: room)
        }
    }

    private func sendEdit(_ edit: Edit, in room: String) async {
        guard supportedActions.contains(.edit), !edit.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
        guard currentMessage(edit.message.id, in: room)?.canEdit == true else {
            failed = true
            return
        }
        let sent = await perform(.edit(id: edit.message.id, text: edit.text), in: room)
        if sent, edits[room] == edit { edits[room] = nil }
    }

    private func react(to id: String, emoji: String, in room: String) async {
        guard supportedActions.contains(.react), let target = currentMessage(id, in: room), target.canReact else { return }
        let present = !target.reactions.contains { $0.key == emoji && $0.isMine }
        _ = await perform(.react(id: id, emoji: emoji, present: present), in: room)
    }

    private func delete(_ id: String, in room: String) async {
        guard supportedActions.contains(.delete), currentMessage(id, in: room)?.canDelete == true else { return }
        let sent = await perform(.delete(id: id), in: room)
        if sent, edits[room]?.message.id == id { edits[room] = nil }
    }

    private func perform(_ operation: Client.Mutation, in room: String) async -> Bool {
        guard let client, selected == room, loadedRoom == room, canWrite(to: room), !mutating else { return false }
        mutating = true
        defer { mutating = false }
        snapshotRequest &+= 1
        let request = snapshotRequest
        do {
            let attempt: Attempt
            if let previous = attempts[room], previous.operation == operation {
                attempt = previous
            } else {
                attempt = Attempt(operation: operation, nonce: try Client.nonce())
                attempts[room] = attempt
            }
            let snapshot = try await client.mutate(operation, room: room, nonce: attempt.nonce)
            if request == snapshotRequest { try apply(snapshot, room: room) }
            attempts[room] = nil
            await refresh(drive: true)
            return true
        } catch {
            failed = true
            return false
        }
    }

    private func retry(_ line: Snapshot.Line, in room: String) async {
        guard let client, selected == room, canWrite(to: room), line.outgoing, line.status == .failed else { return }
        do {
            _ = try await client.retry(room: room, id: line.id)
            await refresh(drive: true)
        } catch { failed = true }
    }

}

/// The signed probe verifies a fresh synthetic store even when AppKit creates no window.
@MainActor
public enum IskraXNativeProbe {
    private typealias Client = IskraXNativeConversationClient
    private typealias Snapshot = Client.Snapshot

    public nonisolated static var wasRequested: Bool {
        CommandLine.arguments.contains("--probe-iskra-x-native-chat")
    }

    public nonisolated static func runAndExit() -> Never {
        Task { @MainActor in await verifyAndExit() }
        Task.detached {
            try? await Task.sleep(for: .seconds(90))
            FileHandle.standardOutput.write(Data("Iskra X conversations: verification timed out\n".utf8))
            exit(2)
        }
        dispatchMain()
    }

    private static func verifyAndExit() async -> Never {
        do {
            let verifySearch = CommandLine.arguments.contains("--verify-native-search")
            let verifyActions = verifySearch || CommandLine.arguments.contains("--verify-native-actions")
            let verifyDraft = CommandLine.arguments.contains("--verify-native-draft")
            let verifyPreferences = CommandLine.arguments.contains("--verify-native-room-preferences")
            let verifyOrganization = CommandLine.arguments.contains("--verify-native-organization")
            let verifyRequests = CommandLine.arguments.contains("--verify-native-requests")
            try await Self.probe(verifyActions: verifyActions, verifySearch: verifySearch, verifyDraft: verifyDraft,
                                 verifyPreferences: verifyPreferences, verifyOrganization: verifyOrganization,
                                 verifyRequests: verifyRequests)
            FileHandle.standardOutput.write(Data("Iskra X conversations: queued offline, reopened, acknowledged\n".utf8))
            if verifyActions {
                let result = "Iskra X conversations: reply reference, edit, reaction and tombstone verified\n"
                FileHandle.standardOutput.write(Data(result.utf8))
            }
            if verifySearch {
                let result = "Iskra X conversations: offline search, edit reindex, and deleted text exclusion verified\n"
                FileHandle.standardOutput.write(Data(result.utf8))
            }
            if verifyDraft {
                let result = "Iskra X conversations: draft reopened and stale clear refused\n"
                FileHandle.standardOutput.write(Data(result.utf8))
            }
            if verifyPreferences {
                let result = "Iskra X conversations: archive, pin, unread and local read cursor verified\n"
                FileHandle.standardOutput.write(Data(result.utf8))
            }
            if verifyOrganization {
                let result = "Iskra X conversations: folders and saved messages reopened; deleted favorite removed\n"
                FileHandle.standardOutput.write(Data(result.utf8))
            }
            if verifyRequests {
                let result = "Iskra X conversations: request setting and block reopened; blocked sending refused\n"
                FileHandle.standardOutput.write(Data(result.utf8))
            }
            exit(0)
        } catch {
            FileHandle.standardOutput.write(Data("Iskra X conversations: verification failed\n".utf8))
            exit(1)
        }
    }

    private static func probe(verifyActions: Bool, verifySearch: Bool, verifyDraft: Bool,
                              verifyPreferences: Bool, verifyOrganization: Bool, verifyRequests: Bool) async throws {
        let client = try Client()
        let probeID = UUID()
        do {
            try await client.open(probeID: probeID)
            let listed = try await client.list()
            guard let room = listed.rooms?.first, room.profile == "native" else {
                throw Client.Failure.invalidResponse
            }
            _ = try await client.setOffline(true)
            let body = "Iskra X native conversation probe"
            _ = try await client.mutate(.send(text: body, replyTo: nil), room: room.id, nonce: Client.nonce())
            let offline = try await client.refresh(room: room.id)
            guard let queued = offline.messages?.first(where: { $0.outgoing && $0.text == body }),
                  queued.status == .queued else { throw Client.Failure.invalidResponse }
            await client.close()
            try await client.open(probeID: probeID)
            let reopened = try await client.timeline(room: room.id)
            guard reopened.messages?.first(where: { $0.id == queued.id })?.status == .queued else {
                throw Client.Failure.invalidResponse
            }
            _ = try await client.setOffline(false)
            let refreshed = try await client.refresh(room: room.id)
            guard refreshed.messages?.first(where: { $0.id == queued.id })?.status == .sent else {
                throw Client.Failure.invalidResponse
            }
            if verifyActions {
                guard Set(listed.actions ?? []).isSuperset(of: ["edit", "delete", "react"]),
                      let peer = refreshed.messages?.first(where: { !$0.outgoing }) else {
                    throw Client.Failure.invalidResponse
                }
                if verifySearch, listed.actions?.contains("search") != true { throw Client.Failure.invalidResponse }
                try await probeActions(client, probeID: probeID, room: room.id, original: queued.id,
                                       peer: peer.id, verifySearch: verifySearch)
            }
            if verifyDraft {
                guard listed.actions?.contains("room_preferences") == true else { throw Client.Failure.invalidResponse }
                try await probeDraft(client, probeID: probeID, room: room.id)
            }
            if verifyPreferences {
                guard listed.actions?.contains("room_preferences") == true else { throw Client.Failure.invalidResponse }
                try await probePreferences(client, probeID: probeID, room: room.id, event: queued.id)
            }
            if verifyOrganization {
                guard listed.actions?.contains("organization") == true else { throw Client.Failure.invalidResponse }
                try await probeOrganization(client, probeID: probeID, room: room.id)
            }
            if verifyRequests {
                guard listed.actions?.contains("requests") == true else { throw Client.Failure.invalidResponse }
                try await probeRequests(client, probeID: probeID, room: room.id)
            }
            await client.close()
            try await client.removeProbeData(probeID)
        } catch {
            await client.close()
            try? await client.removeProbeData(probeID)
            throw error
        }
    }

    private static func probeRequests(_ client: Client, probeID: UUID, room: String) async throws {
        let initial = try await client.contact(room: room)
        guard initial.status == .accepted else { throw Client.Failure.invalidResponse }
        let settings = try await client.contact(room: room, change: .allowRequests(false))
        let blocked = try await client.contact(room: room, change: .block(true))
        guard !settings.acceptsRequests, blocked.status == .blocked, blocked.peer == initial.peer else {
            throw Client.Failure.invalidResponse
        }
        do {
            _ = try await client.mutate(.send(text: "Synthetic blocked attempt", replyTo: nil), room: room, nonce: Client.nonce())
            throw Client.Failure.invalidResponse
        } catch Client.Failure.rejected("policy") {}
        await client.close()
        try await client.open(probeID: probeID)
        let reopened = try await client.contact(room: room)
        guard reopened.status == .blocked, reopened.peer == initial.peer, !reopened.acceptsRequests else {
            throw Client.Failure.invalidResponse
        }
        let unblocked = try await client.contact(room: room, change: .block(false))
        guard unblocked.status == .accepted, unblocked.peer == initial.peer else { throw Client.Failure.invalidResponse }
    }

    private static func probeOrganization(_ client: Client, probeID: UUID, room: String) async throws {
        let folder = try Client.nonce()
        let name = "Synthetic folder"
        _ = try await client.organization(change: .createFolder(id: folder, name: name))
        _ = try await client.organization(change: .setFolderRoom(id: folder, room: room, present: true))
        let text = "A synthetic saved message"
        let sent = try await client.mutate(.send(text: text, replyTo: nil), room: room, nonce: Client.nonce())
        guard let id = sent.messages?.first(where: { $0.outgoing && $0.text == text })?.id else {
            throw Client.Failure.invalidResponse
        }
        _ = try await client.organization(change: .setFavorite(room: room, id: id, present: true))
        await client.close()
        try await client.open(probeID: probeID)
        let reopened = try await client.organization()
        guard reopened.folders.contains(where: { $0.id == folder && $0.name == name && $0.rooms == [room] }),
              reopened.favorites.contains(where: { $0.room == room && $0.message == id && $0.text == text }) else {
            throw Client.Failure.invalidResponse
        }
        _ = try await client.refresh(room: room)
        _ = try await client.mutate(.delete(id: id), room: room, nonce: Client.nonce())
        let updated = try await client.organization(change: .deleteFolder(id: folder))
        guard !updated.folders.contains(where: { $0.id == folder }),
              !updated.favorites.contains(where: { $0.room == room && $0.message == id }) else {
            throw Client.Failure.invalidResponse
        }
    }

    private static func probePreferences(_ client: Client, probeID: UUID, room: String, event: String) async throws {
        var state = try await client.roomPreferences(room: room)
        for change: Client.PreferenceChange in [.archive(true), .pin(true), .markUnread(true)] {
            state = try await client.updateRoomPreferences(room: room, revision: state.revision, change: change)
        }
        await client.close()
        try await client.open(probeID: probeID)
        let reopened = try await client.roomPreferences(room: room)
        guard reopened.revision == state.revision, reopened.archived, reopened.pinOrder != nil,
              reopened.markedUnread else { throw Client.Failure.invalidResponse }
        let marked = try await client.updateRoomPreferences(room: room, revision: reopened.revision, change: .markRead(id: event))
        guard !marked.markedUnread, marked.lastRead == event else { throw Client.Failure.invalidResponse }
    }

    private static func probeDraft(_ client: Client, probeID: UUID, room: String) async throws {
        let initial = try await client.roomPreferences(room: room)
        let text = "  Синтетический черновик 👩‍💻\n"
        let saved = try await client.updateRoomPreferences(room: room, revision: initial.revision, change: .draft(text))
        await client.close()
        try await client.open(probeID: probeID)
        let reopened = try await client.roomPreferences(room: room)
        guard reopened.revision == saved.revision, reopened.draft?.utf8.elementsEqual(text.utf8) == true else {
            throw Client.Failure.invalidResponse
        }
        do {
            _ = try await client.updateRoomPreferences(room: room, revision: initial.revision, change: .draft(nil))
            throw Client.Failure.invalidResponse
        } catch Client.Failure.rejected("operation_conflict") {
            let current = try await client.roomPreferences(room: room)
            guard current.revision == saved.revision, current.draft?.utf8.elementsEqual(text.utf8) == true else {
                throw Client.Failure.invalidResponse
            }
            let cleared = try await client.updateRoomPreferences(room: room, revision: current.revision, change: .draft(nil))
            guard cleared.draft == nil, cleared.revision > current.revision else { throw Client.Failure.invalidResponse }
        }
    }

    private static func probeActions(_ client: Client, probeID: UUID, room: String,
                                     original: String, peer: String, verifySearch: Bool) async throws {
        _ = try await client.setOffline(true)
        if verifySearch {
            let hits = try await client.search("conversation probe")
            guard hits.contains(where: { $0.room == room && $0.message == original }),
                  try await client.search("!?").isEmpty else { throw Client.Failure.invalidResponse }
        }
        let reply = "A synthetic quoted reply"
        let quoted = try await client.mutate(.send(text: reply, replyTo: peer), room: room, nonce: Client.nonce())
        guard quoted.messages?.contains(where: { $0.outgoing && $0.text == reply && $0.replyTo == peer }) == true else {
            throw Client.Failure.invalidResponse
        }

        let edited = "A synthetic corrected message"
        let edit = try await client.mutate(.edit(id: original, text: edited), room: room, nonce: Client.nonce())
        guard edit.messages?.contains(where: { $0.id == original && $0.edited && $0.text == edited }) == true else {
            throw Client.Failure.invalidResponse
        }
        if verifySearch {
            let hits = try await client.search("corrected")
            guard hits.contains(where: { $0.room == room && $0.message == original && $0.text == edited }),
                  try await client.search("conversation probe").isEmpty else { throw Client.Failure.invalidResponse }
        }

        let emoji = "👍"
        let reaction = try await client.mutate(.react(id: peer, emoji: emoji, present: true),
                                               room: room, nonce: Client.nonce())
        guard hasProbeReaction(reaction, peer: peer, emoji: emoji) else { throw Client.Failure.invalidResponse }

        _ = try await client.mutate(.delete(id: original), room: room, nonce: Client.nonce())
        await client.close()
        try await client.open(probeID: probeID)
        let reopened = try await client.refresh(room: room)
        guard reopened.messages?.contains(where: { $0.id == original && $0.deleted && $0.text == nil }) == true,
              hasProbeReaction(reopened, peer: peer, emoji: emoji) else { throw Client.Failure.invalidResponse }
        if verifySearch {
            guard try await client.search("corrected").isEmpty else { throw Client.Failure.invalidResponse }
        }
    }

    private static func hasProbeReaction(_ snapshot: Snapshot, peer: String, emoji: String) -> Bool {
        snapshot.messages?.first(where: { $0.id == peer })?.reactions?
            .contains(where: { $0.emoji == emoji && $0.count == 1 && $0.selected }) == true
    }
}
#endif
