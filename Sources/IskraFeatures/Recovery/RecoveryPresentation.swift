import IskraDesign
import SwiftUI

struct RecoveryPageHeading: View {
    let title: Text
    let message: Text

    var body: some View {
        VStack(spacing: Theme.Spacing.close) {
            title.font(.title2.weight(.semibold))
            message.font(.callout).foregroundStyle(.secondary)
        }
        .multilineTextAlignment(.center)
    }
}

struct RecoveryKeyPresentation: View {
    let code: String
    let title: Text
    let help: Text
    var warning: Text?

    @State private var hasCopied = false

    var body: some View {
        VStack(spacing: Theme.Spacing.roomy) {
            Image(systemName: "key.horizontal.fill")
                .font(.largeTitle)
                .foregroundStyle(.orange)
                .accessibilityHidden(true)

            title.font(.title2.weight(.semibold))
            help.font(.callout).foregroundStyle(.secondary)

            Text(code)
                .font(.body.monospaced())
                .textSelection(.enabled)
                .privacySensitive()
                .padding(Theme.Spacing.roomy)
                .frame(maxWidth: .infinity)
                .background(.fill.tertiary, in: .rect(cornerRadius: Theme.Radius.card, style: .continuous))

            if let warning {
                Label {
                    warning
                } icon: {
                    Image(systemName: "exclamationmark.triangle.fill")
                }
                .font(.footnote)
                .foregroundStyle(.orange)
                .multilineTextAlignment(.leading)
                .padding(Theme.Spacing.normal)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(.orange.opacity(Theme.Backdrop.wash),
                            in: .rect(cornerRadius: Theme.Radius.control, style: .continuous))
            }

            Button {
                Clipboard.copySecret(code)
                hasCopied = true
            } label: {
                Label(String(app: hasCopied ? Strings.Encryption.keyCopied : Strings.Encryption.copyKey),
                      systemImage: hasCopied ? "checkmark" : "doc.on.doc")
                    .frame(maxWidth: .infinity)
            }
            .buttonStyle(.glassSecondary)
        }
        .multilineTextAlignment(.center)
    }
}
