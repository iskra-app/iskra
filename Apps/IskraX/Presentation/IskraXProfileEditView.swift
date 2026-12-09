#if ISKRA_X_STANDALONE
import IskraDesign
import PhotosUI
import SwiftUI

struct IskraXProfileEditView: View {
    let npub: String
    let save: (String, Data?, Bool, String?) async throws -> Void

    @State private var name: String
    @State private var photo: Data?
    @State private var publish = false
    @State private var changePublicPicture = false
    @State private var pictureURL = ""
    @State private var busy = false
    @State private var failed = false
    @State private var choosingPicture = false
    @State private var pictureItem: PhotosPickerItem?
    @State private var cropping: AvatarCropRequest?
    @Environment(\.dismiss) private var dismiss

    init(npub: String, name: String, photo: Data?,
         save: @escaping (String, Data?, Bool, String?) async throws -> Void) {
        self.npub = npub
        self.save = save
        _name = State(initialValue: name)
        _photo = State(initialValue: photo)
    }

    var body: some View {
        Form {
            Section {
                Menu {
                    Button { choosingPicture = true } label: {
                        Label(Strings.Picture.change, systemImage: "photo")
                    }
                    if photo != nil {
                        Button(role: .destructive) { photo = nil } label: {
                            Label(Strings.Picture.remove, systemImage: "trash")
                        }
                    }
                } label: {
                    IskraXAvatar(name: name, size: Theme.Size.avatarProfile, picture: photo)
                        .overlay { Circle().fill(.black.opacity(0.4)) }
                        .overlay { Image(systemName: "pencil").font(.title.weight(.semibold)).foregroundStyle(.white) }
                        .contentShape(.circle)
                }
                .menuStyle(.button)
                .buttonStyle(.plain)
                .menuIndicator(.hidden)
                .accessibilityLabel(Text(Strings.Picture.edit))
                .frame(maxWidth: .infinity)
                .padding(.vertical, Theme.Spacing.roomy)
                .profileHeaderRow()
            }
            Section {
                TextField(String(app: Strings.Account.namePlaceholder), text: $name)
                    .submitLabel(.done)
                    .onSubmit { Task { await saveProfile() } }
            } header: {
                Text(Strings.Account.nameHeader)
            }
            Section {
                Text(npub).monospaced().foregroundStyle(.secondary).textSelection(.enabled)
            } header: {
                Text(verbatim: "Nostr")
            }
            Section {
                Toggle("iskraX.profile.publish", isOn: $publish).accentControl()
                if publish {
                    Toggle("iskraX.profile.changePublicPicture", isOn: $changePublicPicture).accentControl()
                    if changePublicPicture {
                        TextField("https://", text: $pictureURL).autocorrectionDisabled()
                    }
                }
            } footer: {
                Text("iskraX.profile.publicHelp")
            }
        }
        .formStyle(.groupedRows)
        .profileScreen()
        .disabled(busy)
        .toolbar {
            ToolbarItem(placement: .confirmationAction) {
                if busy { ProgressView() }
                else {
                    Button(String(app: Strings.Account.save)) { Task { await saveProfile() } }
                        .disabled(!validName)
                }
            }
        }
        .photosPicker(isPresented: $choosingPicture, selection: $pictureItem, matching: .images)
        .task(id: pictureItem) {
            guard let item = pictureItem else { return }
            guard let bytes = await imageData(from: item), let image = AvatarCrop.image(from: bytes) else {
                if !Task.isCancelled { failed = true }
                return
            }
            guard !Task.isCancelled else { return }
            cropping = AvatarCropRequest(image: image)
        }
        .pageSheet(item: $cropping, onDismiss: { pictureItem = nil }) { request in
            AvatarCropper(image: request.image, onCancel: { cropping = nil }, onDone: {
                photo = $0
                cropping = nil
            })
        }
        .alert(String(app: Strings.Problem.title), isPresented: $failed) {
            Button(String(app: Strings.Problem.ok), role: .cancel) {}
        } message: {
            Text(LocalizedStringKey(publish ? "iskraX.profile.publishFailed" : "iskraX.profile.saveFailed"))
        }
    }

    private var trimmedName: String { name.trimmingCharacters(in: .whitespacesAndNewlines) }
    private var validName: Bool {
        !trimmedName.isEmpty && trimmedName.utf8.count <= 256
            && !trimmedName.unicodeScalars.contains(where: CharacterSet.controlCharacters.contains)
    }

    private func saveProfile() async {
        guard validName, !busy else { return }
        busy = true
        defer { busy = false }
        do {
            let picture = publish && changePublicPicture ? pictureURL.trimmingCharacters(in: .whitespacesAndNewlines) : nil
            try await save(trimmedName, photo, publish, picture)
            dismiss()
        } catch { failed = true }
    }
}
#endif
