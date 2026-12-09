import IskraDesign
import SwiftUI

struct ComposerControlIcon: View {
    let symbol: String
    let size: CGFloat
    var isPrimary = false
    var tint: Color?
    var rotation = Angle.zero

    @Environment(\.accent) private var accent
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        let glyph = Image(systemName: symbol)
            .font(.body.weight(.semibold))
            // `foreground(in:)` and not `foreground`. The difference is the whole of why the send
            // button came out blank on the colourless theme: mono's plain `foreground` is
            // `.background`, a *contextual* style meaning "the background of whatever this is drawn
            // into" — and what this is drawn into is a pill of glass, so the arrow was painted the
            // colour of the pill it was written on. `AccentTheme` already spells the pair out for
            // exactly this case; the composer was the one place still asking the other way.
            .foregroundStyle(isPrimary ? (tint != nil ? AnyShapeStyle(.white) : accent.foreground(in: scheme))
                                       : AnyShapeStyle(.primary))
            // Turned *before* the frame, so the frame still centres it. Rotation does not
            // change a view's layout size, so the glyph spins inside a square that never
            // moves — and the glass, applied after the frame, never turns at all.
            .rotationEffect(rotation)
            .frame(width: size, height: size)

        if isPrimary {
            glyph.primaryActionGlass(tint: tint ?? accent.solid(in: scheme), in: .circle)
                .contentShape(.circle)
        } else {
            glyph.navigationGlass(in: .circle)
                .contentShape(.circle)
        }
    }
}

struct ComposerAttachmentLabel: View {
    let title: LocalizedStringResource
    let systemImage: String

    var body: some View {
        Label {
            Text(title).font(.body)
        } icon: {
            Image(systemName: systemImage).font(.body.weight(.semibold))
        }
        .foregroundStyle(.primary)
        .padding(.horizontal, Theme.Spacing.roomy)
    }
}
