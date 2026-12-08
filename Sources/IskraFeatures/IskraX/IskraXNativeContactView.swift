#if DEBUG
import IskraCore
import IskraDesign
import SwiftUI

enum IskraXNativeContactStrings {
    static func text(_ key: String.LocalizationValue) -> String {
        String(localized: key, table: "IskraXChats", bundle: .module)
    }
}

struct IskraXNativeContactView: View {
    typealias Client = IskraXNativeConversationClient

    let title: String
    let contact: Client.Contact
    let busy: Bool
    let onChange: (Client.ContactChange) -> Void

    @State private var confirmingBlock = false
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            Form {
                Section(IskraXNativeContactStrings.text("Contact fingerprint")) {
                    Text(contact.peer).font(.caption.monospaced()).textSelection(.enabled)
                }
                Section {
                    Toggle(IskraXNativeContactStrings.text("Allow message requests"), isOn: Binding(
                        get: { contact.acceptsRequests }, set: { onChange(.allowRequests($0)) }
                    ))
                }
                Section {
                    if contact.status == .blocked {
                        Button(String(app: Strings.Profile.unblockUser)) { onChange(.block(false)) }
                    } else {
                        Button(String(app: Strings.Profile.blockUser), role: .destructive) { confirmingBlock = true }
                    }
                }
            }
            .formStyle(.groupedRows)
            .disabled(busy)
            .navigationTitle(title)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(String(app: Strings.Folders.done)) { dismiss() }
                }
            }
            .confirmationDialog(Text(Strings.Profile.blockUser), isPresented: $confirmingBlock, titleVisibility: .visible) {
                Button(String(app: Strings.Profile.blockUser), role: .destructive) { onChange(.block(true)) }
                Button(String(app: Strings.Folders.cancel), role: .cancel) {}
            }
        }
    }
}

struct IskraXNativeRequestFooter: View {
    typealias Client = IskraXNativeConversationClient

    let status: Client.Contact.Status
    let busy: Bool
    let onChange: (Client.ContactChange) -> Void

    var body: some View {
        VStack(spacing: Theme.Spacing.close) {
            switch status {
            case .pending:
                Text(IskraXNativeContactStrings.text("Message request"))
                    .accessibilityAddTraits(.isHeader)
                HStack {
                    Button(IskraXNativeContactStrings.text("Accept request")) { onChange(.decide(accept: true)) }
                        .buttonStyle(.glassAction)
                    Button(String(app: Strings.RoomList.Invite.decline)) { onChange(.decide(accept: false)) }
                        .buttonStyle(.glassSecondary)
                }
                .disabled(busy)
            case .blocked:
                Text(Strings.Profile.blockedNotice)
                Button(String(app: Strings.Profile.unblockUser)) { onChange(.block(false)) }
                    .buttonStyle(.glassSecondary)
                    .disabled(busy)
            case .declined:
                Text(IskraXNativeContactStrings.text("Message request declined"))
            case .accepted:
                EmptyView()
            }
        }
        .frame(maxWidth: .infinity)
        .padding(Theme.Spacing.roomy)
        .foregroundStyle(.secondary)
    }
}
#endif
