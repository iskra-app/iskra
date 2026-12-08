#if DEBUG
import IskraCore
import IskraDesign
import SwiftUI

enum IskraXNativeOrganizationPage: String, Identifiable {
    case folders, favorites
    var id: Self { self }
}

enum IskraXNativeOrganizationStrings {
    static let favorites = LocalizedStringResource("Saved messages", table: "IskraXChats", bundle: .atURL(Bundle.module.bundleURL))
    static let save = LocalizedStringResource("Save message", table: "IskraXChats", bundle: .atURL(Bundle.module.bundleURL))
    static let remove = LocalizedStringResource("Remove saved message", table: "IskraXChats", bundle: .atURL(Bundle.module.bundleURL))
}

struct IskraXNativeOrganizationView: View {
    typealias Client = IskraXNativeConversationClient
    typealias Folder = Client.Organization.Folder
    typealias Hit = Client.Snapshot.SearchHit

    let page: IskraXNativeOrganizationPage
    let organization: Client.Organization?
    let favorites: [Hit]
    let rooms: [RoomSummary]
    let busy: Bool
    let onMutation: (Client.OrganizationChange) -> Void
    let onCreate: (String) -> Void
    let onOpen: (Hit) -> Void

    @State private var newName = ""
    @State private var addingFolder = false
    @State private var deleting: Folder?
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            Group {
                switch page {
                case .folders: folderList
                case .favorites: favoritesList
                }
            }
            .navigationTitle(Text(page == .folders ? Strings.Folders.title : IskraXNativeOrganizationStrings.favorites))
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(String(app: Strings.Folders.done)) { dismiss() }
                }
            }
        }
    }

    private var folderList: some View {
        Form {
            Section {
                ForEach(organization?.folders ?? []) { folder in
                    NavigationLink(value: folder.id) { Label(folder.name, systemImage: "folder") }
                }
            }
            Section {
                Button {
                    newName = ""
                    addingFolder = true
                } label: { Label(String(app: Strings.Folders.new), systemImage: "folder.badge.plus") }
                    .disabled(busy || organization == nil)
            }
        }
        .formStyle(.groupedRows)
        .navigationDestination(for: String.self) { id in
            if let folder = organization?.folders.first(where: { $0.id == id }) {
                folderMembership(folder)
            }
        }
        .alert(String(app: Strings.Folders.new), isPresented: $addingFolder) {
            TextField(String(app: Strings.Folders.namePlaceholder), text: $newName)
            Button(String(app: Strings.Folders.add)) { onCreate(newName.trimmingCharacters(in: .whitespacesAndNewlines)) }
                .disabled(newName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            Button(String(app: Strings.Folders.cancel), role: .cancel) {}
        }
    }

    private func folderMembership(_ folder: Folder) -> some View {
        Form {
            Section(String(app: Strings.Folders.includedHeader)) {
                ForEach(rooms) { room in
                    Toggle(room.name, isOn: Binding(get: { folder.rooms.contains(room.id) }, set: { present in
                        onMutation(.setFolderRoom(id: folder.id, room: room.id, present: present))
                    }))
                    .disabled(busy)
                }
            }
            Section {
                Button(String(app: Strings.Folders.delete), role: .destructive) { deleting = folder }
                    .disabled(busy)
            }
        }
        .formStyle(.groupedRows)
        .navigationTitle(folder.name)
        .confirmationDialog(Text(Strings.Folders.deleteQuestion(folder.name)),
                            isPresented: Binding(get: { deleting?.id == folder.id }, set: { if !$0 { deleting = nil } }),
                            titleVisibility: .visible) {
            Button(String(app: Strings.Folders.delete), role: .destructive) {
                deleting = nil
                onMutation(.deleteFolder(id: folder.id))
            }
        } message: { Text(Strings.Folders.deleteHelp) }
    }

    private var favoritesList: some View {
        List {
            ForEach(favorites) { hit in
                if let room = rooms.first(where: { $0.id == hit.room }) {
                    Button { onOpen(hit) } label: {
                        VStack(alignment: .leading, spacing: Theme.Spacing.tight) {
                            Text(room.name).font(.subheadline.weight(.semibold))
                            Text(hit.text).font(.subheadline).foregroundStyle(.secondary).lineLimit(2)
                        }
                    }
                    .buttonStyle(.plain)
                    .swipeActions {
                        Button(role: .destructive) {
                            onMutation(.setFavorite(room: hit.room, id: hit.message, present: false))
                        } label: { Label { Text(IskraXNativeOrganizationStrings.remove) } icon: { Image(systemName: "star.slash") } }
                        .disabled(busy)
                    }
                }
            }
        }
        .listStyle(.plain)
        .overlay {
            if favorites.isEmpty {
                ContentUnavailableView(String(localized: IskraXNativeOrganizationStrings.favorites), systemImage: "star")
            }
        }
    }
}
#endif
