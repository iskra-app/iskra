#if DEBUG || ISKRA_X_STANDALONE
import IskraDesign
import SwiftUI

@MainActor
@Observable
final class IskraXEmergencyPresentation {
    static let shared = IskraXEmergencyPresentation()
    var pinAction: EmergencyPINAction?
    var recoveryOnly = false

    static var erasureDescription: LocalizedStringKey {
        #if ISKRA_X_STANDALONE
        "Erase all local Iskra X accounts, chat history, drafts and downloaded attachments on this device. Other devices and cloud copies are kept."
        #else
        "Erase all local Iskra X accounts, chat history, drafts and downloaded attachments on this device. Other devices, cloud copies and Matrix accounts are kept."
        #endif
    }
}

/// Reuses the app lock's padlock and form styles. The account SDK owns erasure and recovery.
struct IskraXEmergencyHeader: View {
    let locked: Bool

    var body: some View {
        VStack(spacing: Theme.Spacing.generous) {
            Image(systemName: "lock.fill")
                .font(.system(size: Theme.Size.avatarLarge))
                .foregroundStyle(.secondary)
                .accessibilityHidden(true)
            Text(locked ? "Iskra X is locked" : "Emergency lock",
                 tableName: "IskraXEmergency", bundle: .module)
                .font(.headline)
                .accessibilityAddTraits(.isHeader)
            Text(locked
                 ? "Use a recovery kit or link this device again. You can also open a recovery archive for reading."
                 : IskraXEmergencyPresentation.erasureDescription,
                 tableName: "IskraXEmergency", bundle: .module)
                .font(.callout)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
        }
    }
}

struct IskraXEmergencyPINPrompt: View {
    let setup: Bool
    let submit: (String) async throws -> Bool
    @State private var pin = ""
    @State private var repeated = ""
    @State private var working = false
    @State private var failure: LocalizedStringKey?
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            VStack(spacing: Theme.Spacing.generous) {
                if !setup {
                    label("Entering the emergency PIN here erases the local Iskra X data on this device.")
                        .font(.callout)
                        .foregroundStyle(.secondary)
                }
                pinField("Emergency PIN", $pin)
                if setup { pinField("Confirm emergency PIN", $repeated) }
                if let failure {
                    label(failure).foregroundStyle(.secondary).accessibilityAddTraits(.isStaticText)
                }
                Button {
                    verify()
                } label: { label(setup ? "Set emergency PIN" : "Enter emergency PIN") }
                    .buttonStyle(.glassAction)
                    .disabled(pin.isEmpty || (setup && repeated.isEmpty) || working)
            }
            .padding(Theme.Spacing.generous)
            .frame(maxWidth: Theme.Size.signInColumn)
            .navigationTitle(label("Emergency PIN"))
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(role: .cancel) { dismiss() } label: { Text(Strings.Recovery.close) }
                        .disabled(working)
                }
            }
        }
        .interactiveDismissDisabled(working)
    }

    private func pinField(_ placeholder: LocalizedStringKey, _ binding: Binding<String>) -> some View {
        SecureField("", text: binding, prompt: label(placeholder))
            .entryField()
            .privacySensitive()
            .accessibilityLabel(label(placeholder))
            #if os(iOS)
            .keyboardType(.numberPad)
            #endif
    }

    private func verify() {
        guard !working else { return }
        guard !setup || pin == repeated else {
            failure = "The emergency PINs don't match"
            return
        }
        working = true
        failure = nil
        let value = pin
        pin = ""
        repeated = ""
        Task {
            defer { working = false }
            do {
                if try await submit(value) {
                    dismiss()
                } else {
                    failure = "Incorrect emergency PIN"
                }
            } catch {
                failure = setup ? "Could not set the emergency PIN" : "Emergency lock could not finish. Retry before using recovery."
            }
        }
    }

    private func label(_ key: LocalizedStringKey) -> Text {
        Text(key, tableName: "IskraXEmergency", bundle: .module)
    }
}
#endif
