#if ISKRA_X_STANDALONE
import IskraDesign
import SwiftUI

struct IskraXPublicRooms: View {
    let account: IskraXAccountClient
    @State private var rooms: [IskraXGroupWire.PublicRoom]?
    @State private var failed = false
    @State private var query = ""

    var body: some View {
        List {
            if failed {
                Section {
                    Text("iskraX.directory.unavailable").foregroundStyle(.secondary)
                    Button(String(app: Strings.Room.tryAgain)) { Task { await load() } }
                }
            } else if let rooms {
                let filtered = rooms.filter { query.isEmpty || $0.name.localizedCaseInsensitiveContains(query) }
                if filtered.isEmpty { Text(Strings.RoomList.New.noRooms).foregroundStyle(.secondary) }
                ForEach(filtered) { room in
                    NavigationLink {
                        IskraXPublicRoomInfo(account: account, room: room)
                    } label: {
                        Label(room.name, systemImage: "person.3")
                    }
                }
            } else {
                ProgressView()
            }
        }
        .listStyle(.plain)
        .searchable(text: $query, prompt: Text(Strings.RoomList.New.roomsPrompt))
        .navigationTitle(Text(Strings.RoomList.New.publicRooms))
        .toolbarTitleDisplayMode(.inline)
        .task { await load() }
        .refreshable { await load() }
    }

    private func load() async {
        failed = false
        do {
            let reply = try await IskraXGroupWire.send(.init(command: "public_rooms"), via: account)
            guard let entries = reply.publicRooms else { throw IskraXGroupWire.Failure.invalid }
            rooms = entries.sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
        } catch is CancellationError {
        } catch { failed = true }
    }
}

private struct IskraXPublicRoomInfo: View {
    let account: IskraXAccountClient
    let room: IskraXGroupWire.PublicRoom
    @State private var card: String?

    var body: some View {
        Form {
            Section {
                ProfileHeaderLayout(name: room.name, subtitle: room.publisher, isSubtitleSelectable: true) {
                    IskraXAvatar(name: room.name, size: Theme.Size.avatarProfile)
                }
            }
            .profileHeaderRow()
            Section {
                if let card {
                    ShareLink(item: card, subject: Text(room.name)) {
                        Label("iskraX.directory.request", systemImage: "person.badge.plus")
                    }
                } else {
                    NavigationLink {
                        IskraXGroupInvitationsView(account: account)
                    } label: {
                        Label("iskraX.directory.prepareCard", systemImage: "person.text.rectangle")
                    }
                }
            } footer: {
                Text("iskraX.directory.requestHelp")
            }
        }
        .formStyle(.groupedRows)
        .profileScreen()
        .task { card = try? await IskraXGroupWire.send(.init(command: "delivery_settings"), via: account).invite?.descriptor }
    }
}

struct IskraXRoomListingSettings: View {
    let account: IskraXAccountClient
    let room: String
    @State private var owner = false
    @State private var busy = false
    @State private var confirmListing = false
    @State private var failed = false
    @State private var lastChange: Bool?

    var body: some View {
        if owner {
            Section {
                Button { confirmListing = true } label: {
                    Label("iskraX.directory.list", systemImage: "globe")
                }
                Button(role: .destructive) { Task { await set(false) } } label: {
                    Label("iskraX.directory.unlist", systemImage: "globe.badge.chevron.backward")
                }
                if let lastChange {
                    Text(LocalizedStringKey(lastChange ? "iskraX.directory.listed" : "iskraX.directory.unlisted"))
                        .foregroundStyle(.secondary)
                }
                if failed { Text("iskraX.directory.unavailable").foregroundStyle(.secondary) }
            } footer: {
                Text("iskraX.directory.listHelp")
            }
            .disabled(busy)
            .confirmationDialog(Text("iskraX.directory.list"), isPresented: $confirmListing, titleVisibility: .visible) {
                Button("iskraX.directory.list") { Task { await set(true) } }
            } message: { Text("iskraX.directory.listHelp") }
        } else {
            Color.clear.frame(height: 0).listRowInsets(EdgeInsets()).listRowBackground(Color.clear)
                .listRowSeparator(.hidden)
                .task(id: room) {
                    let result = try? await IskraXGroupWire.send(.init(command: "group_members", room: room), via: account)
                    owner = result?.canRemove == true
                }
        }
    }

    private func set(_ listed: Bool) async {
        guard !busy else { return }
        busy = true
        failed = false
        defer { busy = false }
        do {
            let result = try await IskraXGroupWire.send(.init(command: "list_public_room", room: room, listed: listed), via: account)
            guard result.published == true else { throw IskraXGroupWire.Failure.invalid }
            lastChange = listed
        } catch { failed = true }
    }
}
#endif
