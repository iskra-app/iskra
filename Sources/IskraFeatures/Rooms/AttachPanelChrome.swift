import SwiftUI
import IskraDesign

/// What every window has: its content filling it, opaque, and floating over the bottom of that a
/// way back on the left and the one thing to do on the right.
///
/// Opaque, because what is in here is content and glass does not go on content. The surface under
/// it is glass only so that there is something to morph: the choice in `MessageComposer`, grown.
struct AttachPanelChrome<Content: View, Above: View, Action: View>: View {
    let onBack: () -> Void
    @ViewBuilder let content: Content
    @ViewBuilder let above: Above
    @ViewBuilder let action: Action

    /// How far the floating buttons reach up from the bottom of the window, for content that
    /// scrolls and has to be able to get out from under them.
    static var buttonClearance: CGFloat {
        Theme.Size.composerControl + 2 * Theme.Spacing.roomy
    }

    var body: some View {
        content
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(.background)
            .overlay(alignment: .bottom) {
                NavigationGlassGroup(spacing: Theme.Spacing.close) {
                    VStack(spacing: Theme.Spacing.close) {
                        above
                        HStack(spacing: Theme.Spacing.close) {
                            AttachPanelCircle(systemImage: "chevron.backward",
                                              label: Strings.Room.attachBack,
                                              action: onBack)
                                .keyboardShortcut(.cancelAction)
                            Spacer(minLength: 0)
                            action
                        }
                    }
                }
                .padding(Theme.Spacing.roomy)
            }
            .clipShape(.rect(cornerRadius: Theme.Radius.attachPanel, style: .continuous))
            .contentShape(.rect(cornerRadius: Theme.Radius.attachPanel, style: .continuous))
    }
}

extension AttachPanelChrome where Above == EmptyView {
    init(onBack: @escaping () -> Void,
         @ViewBuilder content: () -> Content,
         @ViewBuilder action: () -> Action) {
        self.init(onBack: onBack, content: content, above: { EmptyView() }, action: action)
    }
}

/// A round button floating over a window: the way back, or "my location".
struct AttachPanelCircle: View {
    let systemImage: String
    let label: LocalizedStringResource
    let action: () -> Void

    @ScaledSize(Theme.Size.composerControl) private var control

    var body: some View {
        Button(action: action) {
            Image(systemName: systemImage)
                .font(.body.weight(.semibold))
                .foregroundStyle(.primary)
                .frame(width: control, height: control)
                .navigationGlass(in: .circle)
                .contentShape(.circle)
        }
        .buttonStyle(.plain)
        .accessibilityLabel(Text(label))
    }
}

/// A capsule floating over a window. Primary is the one that finishes the job, painted the accent
/// the way the composer's send button is; one that cannot be pressed yet goes back to plain glass,
/// because an accent says "press me".
struct AttachPanelAction: View {
    let label: LocalizedStringResource
    var systemImage: String?
    var isPrimary = false
    var isEnabled = true
    let action: () -> Void

    @Environment(\.accent) private var accent
    @Environment(\.colorScheme) private var scheme
    @ScaledSize(Theme.Size.composerControl) private var control

    var body: some View {
        Button(action: action) {
            title
                .font(.body.weight(.semibold))
                .lineLimit(1)
                .foregroundStyle(foreground)
                .padding(.horizontal, Theme.Spacing.roomy)
                .frame(height: control)
                .modifier(Surface(isTinted: isPrimary && isEnabled, tint: accent.color))
                .contentShape(.capsule)
        }
        .buttonStyle(.plain)
        .disabled(!isEnabled)
    }

    @ViewBuilder
    private var title: some View {
        if let systemImage {
            Label { Text(label) } icon: { Image(systemName: systemImage) }
        } else {
            Text(label)
        }
    }

    private var foreground: AnyShapeStyle {
        guard isEnabled else { return AnyShapeStyle(.secondary) }
        return isPrimary ? accent.foreground(in: scheme) : AnyShapeStyle(.primary)
    }

    private struct Surface: ViewModifier {
        let isTinted: Bool
        let tint: Color

        @ViewBuilder
        func body(content: Content) -> some View {
            if isTinted {
                content.primaryActionGlass(tint: tint, in: .capsule)
            } else {
                content.navigationGlass(in: .capsule)
            }
        }
    }
}
