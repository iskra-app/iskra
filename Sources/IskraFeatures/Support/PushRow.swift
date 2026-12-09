import IskraDesign
import SwiftUI

/// A row that pushes a screen, drawn as a `NavigationLink` row is — the words, and a chevron at the
/// end — but a button underneath, so that the screen it opens is pushed by a flag its owner holds
/// and can clear. See `escapeKey`.
struct PushRow<Label: View>: View {
    let action: () -> Void
    @ViewBuilder let label: Label

    var body: some View {
        Button(action: action) { label }
            .buttonStyle(PushRowStyle())
    }
}

private struct PushRowStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        HStack(spacing: Theme.Spacing.close) {
            configuration.label
                .foregroundStyle(.primary)
            Spacer(minLength: 0)
            Image(systemName: "chevron.forward")
                .font(.footnote.weight(.semibold))
                .foregroundStyle(.tertiary)
                .accessibilityHidden(true)
        }
        .contentShape(.rect)
        .opacity(configuration.isPressed ? 0.5 : 1)
    }
}
