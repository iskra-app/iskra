import SwiftUI
import IskraDesign

/// The bar the composer gives its place to while messages are being chosen.
struct MessageSelectionBar: View {
    let count: Int
    let canDelete: Bool
    let canForward: Bool
    let canCopy: Bool
    let onCancel: () -> Void
    let onDelete: () -> Void
    let onForward: () -> Void
    let onCopy: () -> Void

    var body: some View {
        HStack(spacing: Theme.Spacing.normal) {
            Button(String(app: Strings.Message.Selection.cancel), action: onCancel)
                .buttonStyle(.plain)
                .foregroundStyle(.accentInk)

            Text(Strings.Message.Selection.count(count))
                .font(.subheadline.weight(.semibold))
                .monospacedDigit()
                .frame(maxWidth: .infinity)

            HStack(spacing: Theme.Spacing.roomy) {
                action("doc.on.doc", Strings.Message.Menu.copy, enabled: canCopy, perform: onCopy)
                action("arrowshape.turn.up.right", Strings.Message.Menu.forward, enabled: canForward, perform: onForward)
                action("trash", Strings.Message.Menu.delete, enabled: canDelete, tint: .red, perform: onDelete)
            }
        }
        // A capsule, as the composer it stands in for is: a bar with corners of its own read as a
        // panel dropped over the conversation rather than the composer changing what it offers.
        .padding(.horizontal, Theme.Spacing.generous)
        .padding(.vertical, Theme.Spacing.tight)
        .frame(minHeight: Theme.Size.composerControl)
        .navigationGlass(in: .capsule)
        .padding(.horizontal, Theme.Spacing.normal)
        .padding(.vertical, Theme.Spacing.close)
    }

    private func action(_ systemImage: String, _ title: LocalizedStringResource, enabled: Bool,
                        tint: Color? = nil, perform: @escaping () -> Void) -> some View {
        Button(action: perform) {
            Image(systemName: systemImage)
                .font(.body.weight(.semibold))
                .frame(minWidth: Theme.Size.minimumTapTarget, minHeight: Theme.Size.minimumTapTarget)
                .contentShape(.rect)
        }
        .buttonStyle(.plain)
        .foregroundStyle(enabled ? (tint ?? Color.primary) : Color.secondary)
        .disabled(!enabled || count == 0)
        .accessibilityLabel(Text(title))
    }
}
