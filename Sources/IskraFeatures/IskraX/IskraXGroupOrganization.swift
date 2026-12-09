#if DEBUG || ISKRA_X_STANDALONE
#if !ISKRA_X_STANDALONE
import IskraCore
#endif
import IskraDesign
import SwiftUI

@MainActor @Observable
final class IskraXGroupOrganization {
    typealias Wire = IskraXGroupWire

    struct Settings: Decodable {
        struct Anchor: Decodable, Equatable {
            let room: String
            let message: String
        }

        struct Favorite: Decodable, Equatable, Identifiable {
            let room: String
            let message: String
            let text: String

            var id: String { "\(room):\(message)" }
        }

        struct Folder: Decodable, Equatable, Identifiable {
            let id: String
            let name: String
            let rooms: [String]
        }

        let archivedRooms: Set<String>
        let pinnedRooms: [String]
        let unreadRooms: Set<String>
        let readAnchors: [Anchor]
        let favorites: [Favorite]
        let folders: [Folder]

        func visibleRooms(_ rooms: [Wire.Room], archived: Bool, folder id: String?) -> [Wire.Room] {
            let included = id.flatMap { id in folders.first { $0.id == id } }.map { Set($0.rooms) }
            let pinOrder = Dictionary(pinnedRooms.enumerated().map { ($0.element, $0.offset) }, uniquingKeysWith: min)
            return rooms.enumerated().filter { _, room in
                archivedRooms.contains(room.id) == archived && (included?.contains(room.id) ?? true)
            }.sorted { left, right in
                (pinOrder[left.element.id] ?? .max, left.offset) < (pinOrder[right.element.id] ?? .max, right.offset)
            }.map(\.element)
        }

        func readAnchor(in room: String, messages: [Wire.Line]) -> String? {
            guard let anchor = readAnchors.first(where: { $0.room == room }),
                  messages.contains(where: { $0.id == anchor.message && $0.text != nil && !$0.deleted }) else { return nil }
            return anchor.message
        }

        func includes(_ message: String, in room: String) -> Bool {
            favorites.contains { $0.room == room && $0.message == message }
        }
    }

    enum Change: Encodable, Equatable {
        case archive(room: String, archived: Bool)
        case pin(room: String, pinned: Bool)
        case manualUnread(room: String, unread: Bool)
        case readAnchor(room: String, message: String?)
        case favorite(room: String, message: String, present: Bool)
        case folder(id: String, name: String?)
        case folderRoom(folder: String, room: String, present: Bool)

        private enum CodingKeys: String, CodingKey {
            case kind, room, archived, pinned, unread, message, present, id, name, folder
        }

        func encode(to encoder: Encoder) throws {
            var container = encoder.container(keyedBy: CodingKeys.self)
            switch self {
            case let .archive(room, archived):
                try container.encode("archive", forKey: .kind)
                try container.encode(room, forKey: .room)
                try container.encode(archived, forKey: .archived)
            case let .pin(room, pinned):
                try container.encode("pin", forKey: .kind)
                try container.encode(room, forKey: .room)
                try container.encode(pinned, forKey: .pinned)
            case let .manualUnread(room, unread):
                try container.encode("manual_unread", forKey: .kind)
                try container.encode(room, forKey: .room)
                try container.encode(unread, forKey: .unread)
            case let .readAnchor(room, message):
                try container.encode("read_anchor", forKey: .kind)
                try container.encode(room, forKey: .room)
                try container.encode(message, forKey: .message)
            case let .favorite(room, message, present):
                try container.encode("favorite", forKey: .kind)
                try container.encode(room, forKey: .room)
                try container.encode(message, forKey: .message)
                try container.encode(present, forKey: .present)
            case let .folder(id, name):
                try container.encode("folder", forKey: .kind)
                try container.encode(id, forKey: .id)
                try container.encode(name, forKey: .name)
            case let .folderRoom(folder, room, present):
                try container.encode("folder_room", forKey: .kind)
                try container.encode(folder, forKey: .folder)
                try container.encode(room, forKey: .room)
                try container.encode(present, forKey: .present)
            }
        }
    }

    private let account: IskraXAccountClient
    private(set) var settings: Settings?
    private(set) var shared = false
    private(set) var busy = false
    var failed = false
    @ObservationIgnored private var attempt: (change: Change, nonce: String)?

    init(account: IskraXAccountClient) { self.account = account }

    func clear() {
        settings = nil
        shared = false
    }

    func refresh() async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        do {
            let result = try await Wire.send(.init(command: "group_organization"), via: account)
            guard let settings = result.organization, let shared = result.shared else { throw Wire.Failure.invalid }
            self.settings = settings
            self.shared = shared
        } catch is CancellationError {
        } catch {
            clear()
            failed = true
        }
    }

    func apply(_ change: Change) async {
        guard shared, !busy else { return }
        busy = true
        defer { busy = false }
        do {
            let nonce = try attempt.flatMap { $0.change == change ? $0.nonce : nil } ?? IskraXNativeConversationClient.nonce()
            attempt = (change, nonce)
            let result = try await Wire.send(.init(command: "change_group_organization", nonce: nonce, organizationChange: change),
                                             via: account)
            guard let settings = result.organization, result.shared == true else { throw Wire.Failure.invalid }
            self.settings = settings
            attempt = nil
        } catch is CancellationError {
        } catch { failed = true }
    }
}

enum IskraXGroupOrganizationPage: String, Identifiable {
    case folders, favorites
    var id: Self { self }
}

struct IskraXGroupOrganizationView: View {
    typealias Settings = IskraXGroupOrganization.Settings

    let page: IskraXGroupOrganizationPage
    @Bindable var organization: IskraXGroupOrganization
    let rooms: [IskraXGroupWire.Room]
    let openFavorite: (Settings.Favorite) -> Void
    var embedded = false

    @Environment(\.dismiss) private var dismiss
    @State private var name = ""
    @State private var editing: Settings.Folder?
    @State private var newFolderID: String?
    @State private var folderRooms: Set<String> = []
    @State private var savingFolder = false
    @State private var removal: Settings.Folder?
    @State private var confirmRemoval = false

    var body: some View {
        if embedded { list }
        else { NavigationStack { list } }
    }

    private var list: some View {
        Form {
            switch page {
            case .folders:
                Section {
                    folderRows
                    if organization.shared {
                        Button {
                            startFolder()
                        } label: {
                            Label(IskraXGroupStrings.text("New folder"), systemImage: "plus")
                        }
                    }
                }
            case .favorites: favoriteRows
            }
        }
        .formStyle(.groupedRows)
        .disabled(organization.busy)
        .navigationTitle(IskraXGroupStrings.text(page == .folders ? "Folders" : "Saved messages"))
        .toolbar {
            if !embedded {
                ToolbarItem(placement: .cancellationAction) {
                    Button(String(app: Strings.Folders.done)) { dismiss() }
                }
            }
        }
        .task { await organization.refresh() }
        .refreshable { await organization.refresh() }
        .pageSheet(item: $editing, onDismiss: { newFolderID = nil }) { folder in
            NavigationStack {
                folderEditor(folder)
            }
        }
        .alert(IskraXGroupStrings.text("Delete folder?"), isPresented: $confirmRemoval, presenting: removal) { folder in
            Button(IskraXGroupStrings.text("Delete folder"), role: .destructive) {
                Task { await organization.apply(.folder(id: folder.id, name: nil)) }
            }
            Button(String(app: Strings.Folders.cancel), role: .cancel) {}
        } message: { folder in
            Text(folder.name)
        }
        .alert(String(app: Strings.Problem.title), isPresented: $organization.failed) {
            Button(String(app: Strings.Room.tryAgain)) { Task { await organization.refresh() } }
            Button(String(app: Strings.Folders.cancel), role: .cancel) {}
        }
    }

    @ViewBuilder private var folderRows: some View {
        let folders = organization.settings?.folders ?? []
        if folders.isEmpty { Text(IskraXGroupStrings.text("No folders")).foregroundStyle(.secondary) }
        ForEach(folders) { folder in
            Button {
                name = folder.name
                folderRooms = Set(folder.rooms)
                editing = folder
            } label: {
                LabeledContent {
                    Text(folder.rooms.count, format: .number)
                } label: {
                    Label(folder.name, systemImage: "folder")
                }
                .contentShape(.rect)
            }
            .buttonStyle(.plain)
            .contextMenu {
                Button(role: .destructive) {
                    removal = folder
                    confirmRemoval = true
                } label: { Label(IskraXGroupStrings.text("Delete folder"), systemImage: "trash") }
            }
        }
    }

    private func folderEditor(_ folder: Settings.Folder) -> some View {
        Form {
            Section {
                TextField(IskraXGroupStrings.text("Folder name"), text: $name)
            }
            Section {
                ForEach(rooms.filter { $0.status == .active }) { room in
                    Toggle(room.name, isOn: Binding(
                        get: { folderRooms.contains(room.id) },
                        set: { present in
                            if present { folderRooms.insert(room.id) }
                            else { folderRooms.remove(room.id) }
                        }
                    ))
                    .accentControl()
                }
            } header: {
                Text(Strings.RoomList.title)
            }
        }
        .formStyle(.groupedRows)
        .navigationTitle(IskraXGroupStrings.text(newFolderID == folder.id ? "New folder" : "Folders"))
        .toolbar {
            ToolbarItem(placement: .cancellationAction) {
                Button(String(app: Strings.Folders.cancel)) { editing = nil }
            }
            ToolbarItem(placement: .confirmationAction) {
                Button(String(app: Strings.Folders.done)) {
                    Task { await saveFolder(folder.id) }
                }
                .disabled(folderName == nil)
            }
        }
        .disabled(savingFolder || organization.busy || !organization.shared)
        .interactiveDismissDisabled(savingFolder)
        .alert(String(app: Strings.Problem.title), isPresented: $organization.failed) {
            Button(String(app: Strings.Problem.ok), role: .cancel) {}
        }
    }

    private func saveFolder(_ id: String) async {
        guard !savingFolder, !organization.busy, organization.shared, let folderName else { return }
        let current = organization.settings?.folders.first { $0.id == id }
        guard current != nil || newFolderID == id else {
            organization.failed = true
            return
        }
        savingFolder = true
        defer { savingFolder = false }
        if current?.name != folderName {
            await organization.apply(.folder(id: id, name: folderName))
            guard !organization.failed else { return }
        }
        for room in Set(current?.rooms ?? []).symmetricDifference(folderRooms).sorted() {
            await organization.apply(.folderRoom(folder: id, room: room, present: folderRooms.contains(room)))
            guard !organization.failed else { return }
        }
        editing = nil
    }

    @ViewBuilder private var favoriteRows: some View {
        let active = Dictionary(rooms.filter { $0.status == .active }.map { ($0.id, $0.name) }, uniquingKeysWith: { first, _ in first })
        let favorites = organization.settings?.favorites.filter { active[$0.room] != nil } ?? []
        if favorites.isEmpty { Text(IskraXGroupStrings.text("No saved messages")).foregroundStyle(.secondary) }
        ForEach(favorites) { favorite in
            Button { openFavorite(favorite) } label: {
                VStack(alignment: .leading, spacing: Theme.Spacing.tight) {
                    if let name = active[favorite.room] { Text(name).font(.caption).foregroundStyle(.secondary) }
                    Text(favorite.text).lineLimit(2)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .contentShape(.rect)
            }
            .buttonStyle(.plain)
            .contextMenu {
                Button {
                    Task { await organization.apply(.favorite(room: favorite.room, message: favorite.message, present: false)) }
                } label: { Label(IskraXGroupStrings.text("Remove saved message"), systemImage: "star.slash") }
            }
        }
    }

    private var folderName: String? {
        let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, trimmed.utf8.count <= 256,
              !trimmed.unicodeScalars.contains(where: { $0.properties.generalCategory == .control }) else { return nil }
        return trimmed
    }

    private func startFolder() {
        do {
            let id = try IskraXNativeConversationClient.nonce()
            newFolderID = id
            name = ""
            folderRooms = []
            editing = Settings.Folder(id: id, name: "", rooms: [])
        } catch { organization.failed = true }
    }
}
#endif
