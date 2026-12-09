import SwiftUI
import IskraDesign

/// A chat preview's display, assembled by the client without marking the room read.
struct ChatPeekPresentation: Identifiable {
    let id: String
    let name: String
    let hasUnread: Bool
    let avatar: AnyView
    let conversation: AnyView
    let actions: [MessageMenuAction]
    let onOpen: () -> Void
}

@MainActor
@Observable
final class ChatPeekPresenter {
    private(set) var presentation: ChatPeekPresentation?

    /// Bumped on every opening, so the knock can be tied to a change — see `MessageMenuPresenter.lifts`.
    private(set) var lifts = 0

    func present(_ presentation: ChatPeekPresentation) {
        guard self.presentation?.id != presentation.id else { return }
        lifts += 1
        withAnimation(Theme.Timing.menuOpens) { self.presentation = presentation }
    }

    func dismiss() {
        guard presentation != nil else { return }
        withAnimation(.smooth(duration: Theme.Timing.chrome)) { presentation = nil }
    }

    /// Whether a tap on this room's row is really the finger that lifted it, coming back up.
    ///
    /// The hold does not consume the touch — it cannot, or the list would stop scrolling; see
    /// `MessageHold` — so when the finger leaves the glass the row underneath receives an ordinary
    /// tap and opens the chat. Which is precisely the thing the peek exists to avoid: opening the
    /// room reads it. While the card is up the curtain covers every row, so a tap arriving at the
    /// very row being peeked can only be that finger, and it is refused.
    func isPeeking(at roomID: String) -> Bool {
        presentation?.id == roomID
    }
}

extension EnvironmentValues {
    /// The peek, installed once at the root. Optional so that a list drawn anywhere else — a
    /// preview, a test — simply has no long press, rather than a crash.
    @Entry var chatPeek: ChatPeekPresenter?
}

extension View {
    /// Installs the chat peek above the whole app. Goes on at the root, beside
    /// `messageMenuLayer()`, and *before* the environment the root hands down, so that the
    /// messages in the card get the media loader and the rest — see the note there.
    func chatPeekLayer() -> some View {
        modifier(ChatPeekLayer())
    }
}

private struct ChatPeekLayer: ViewModifier {
    @State private var presenter = ChatPeekPresenter()

    func body(content: Content) -> some View {
        content
            .environment(\.chatPeek, presenter)
            .overlay { ChatPeekOverlay(presenter: presenter) }
    }
}

// MARK: - The overlay

private struct ChatPeekOverlay: View {
    let presenter: ChatPeekPresenter

    var body: some View {
        ZStack {
            if let presentation = presenter.presentation {
                MenuCurtain()
                    .ignoresSafeArea()
                    .contentShape(.rect)
                    .onTapGesture { presenter.dismiss() }
                    .accessibilityLabel(Text(Strings.RoomList.Peek.close))
                    .accessibilityAddTraits(.isButton)
                    .accessibilityAction { presenter.dismiss() }
                    .transition(.opacity)

                column(presentation)
                    .transition(.scale(scale: 0.92).combined(with: .opacity))
            }
        }
        // Deaf when empty, for the reason `MessageMenuOverlay` gives: an empty layer over the whole
        // app is exactly what eats a tap six months from now.
        .allowsHitTesting(presenter.presentation != nil)
        .sensoryFeedback(.impact(weight: .medium), trigger: presenter.lifts)
    }

    private func column(_ presentation: ChatPeekPresentation) -> some View {
        VStack(alignment: .leading, spacing: MessageMenu.gap) {
            ChatPeekCard(presentation: presentation, onOpen: { open(presentation) })
                // A fresh card for every room: the store is started by the card and stopped when
                // it goes, and a card reused for the next room would be holding the last one's.
                .id(presentation.id)
                .frame(maxWidth: Theme.Size.peekWidth, maxHeight: Theme.Size.peekHeight)

            actions(presentation)
        }
        .padding(MessageMenu.margin)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        #if os(macOS)
        .onExitCommand { presenter.dismiss() }
        #endif
        // VoiceOver stays inside while it is open — see the same line in `MessageMenuOverlay`.
        .accessibilityAddTraits(.isModal)
    }

    private func actions(_ presentation: ChatPeekPresentation) -> some View {
        VStack(spacing: 0) {
            ForEach(presentation.actions) { action in
                MessageMenuRow(action: action) {
                    presenter.dismiss()
                    action.perform()
                }
            }
        }
        .padding(.vertical, MessageMenuOverlay.listPadding)
        .padding(.horizontal, MessageMenuOverlay.listInset)
        .frame(width: Theme.Size.menuWidth)
        .clipShape(MessageMenuOverlay.panel)
        .navigationGlass(in: MessageMenuOverlay.panel)
    }

    private func open(_ presentation: ChatPeekPresentation) {
        presenter.dismiss()
        presentation.onOpen()
    }
}

private struct ChatPeekCard: View {
    let presentation: ChatPeekPresentation
    let onOpen: () -> Void

    var body: some View {
        VStack(spacing: 0) {
            header
            presentation.conversation
                .environment(\.messageMenu, nil)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .chatWallpaper()
                .background(Color.page)
        }
        .clipShape(RoundedRectangle(cornerRadius: Theme.Radius.menu, style: .continuous))
        .shadow(color: .black.opacity(Theme.Backdrop.wash), radius: Theme.Spacing.normal, y: Theme.Spacing.tight)
    }

    private var header: some View {
        Button(action: onOpen) {
            HStack(spacing: Theme.Spacing.normal) {
                presentation.avatar
                VStack(alignment: .leading, spacing: 0) {
                    Text(presentation.name).font(.headline).lineLimit(1)
                    if presentation.hasUnread {
                        Text(Strings.RoomList.Peek.staysUnread)
                            .font(.caption).foregroundStyle(.secondary).lineLimit(2)
                    }
                }
                Spacer(minLength: 0)
            }
            .padding(.horizontal, Theme.Spacing.roomy)
            .padding(.vertical, Theme.Spacing.normal)
            .frame(maxWidth: .infinity, alignment: .leading)
            .contentShape(.rect)
        }
        .buttonStyle(.plain)
        .background(.bar)
        .accessibilityHint(Text(Strings.RoomList.Peek.open))
    }
}
