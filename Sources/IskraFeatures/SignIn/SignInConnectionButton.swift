import IskraCore
import IskraDesign
import SwiftUI

/// A route can be chosen before discovery. No account or running session is needed.
struct SignInConnectionButton: View {
    let authentication: AuthenticationService
    let server: String
    @AppStorage(TunnelSettings.enabledKey, store: TunnelSettings.store) private var enabled = false
    @AppStorage(TunnelSettings.addressKey, store: TunnelSettings.store) private var address: String?
    @State private var isPresented = false
    @Environment(\.accent) private var accent
    @Environment(\.colorScheme) private var scheme
    @Environment(\.horizontalSizeClass) private var horizontalSizeClass

    private var throughBridge: Bool {
        enabled && !(address ?? TunnelSettings.defaultAddress).trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    var body: some View {
        Button {
            isPresented = true
        } label: {
            Label(String(app: Strings.Connection.title), systemImage: "point.3.filled.connected.trianglepath.dotted")
                .labelStyle(.iconOnly)
                .foregroundStyle(throughBridge ? accent.control(in: scheme) : Color.secondary)
        }
        .buttonStyle(ConnectionButtonStyle())
        .help(Text(Strings.Connection.title))
        .accessibilityAddTraits(throughBridge ? .isSelected : [])
        // On wide phones the sign-in column stops growing before the screen does.
        .padding([.horizontal, .top], Theme.Spacing.generous)
        .frame(maxWidth: horizontalSizeClass == .compact ? Theme.Size.signInColumn : .infinity, alignment: .trailing)
        .frame(maxWidth: .infinity)
        .pageSheet(isPresented: $isPresented) {
            VStack(spacing: 0) {
                HStack {
                    Text(Strings.Connection.title)
                        .font(.title2.bold())
                        .accessibilityAddTraits(.isHeader)
                    Spacer()
                    Button(role: .leaving) { isPresented = false } label: {
                        Label(String(app: Strings.Recovery.close), systemImage: "xmark")
                            .labelStyle(.iconOnly)
                            .foregroundStyle(.secondary)
                    }
                    .buttonStyle(ConnectionButtonStyle())
                }
                .padding([.horizontal, .top], Theme.Spacing.generous)
                ConnectionView(authentication: authentication, server: server)
            }
            #if os(macOS)
            .frame(minWidth: Theme.Size.signInColumn, minHeight: Theme.Size.windowMinimumHeight)
            .presentationSizing(.form)
            #endif
            .scrollContentBackground(.hidden)
            .environment(\.formPage, Color.groupedPage)
            .background(Color.groupedPage)
        }
    }
}

/// Keep the glass neutral even when the window tints native buttons with the text colour.
private struct ConnectionButtonStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(.body.weight(.semibold))
            .frame(width: Theme.Size.minimumTapTarget, height: Theme.Size.minimumTapTarget)
            .contentShape(Circle())
            .secondaryActionGlass(in: Circle())
            .fallbackPress(configuration.isPressed)
    }
}
