#if ISKRA_X_STANDALONE
import IskraDesign
import SwiftUI

struct IskraXMessageMenu<Content: View>: View {
    let message: Message
    let sections: [MessageMenuSection]
    let onReaction: ((String) -> Void)?
    var isPicture = false
    var isCompact = false
    @ViewBuilder let content: () -> Content

    @Environment(\.messageMenu) private var menu
    @Environment(\.messageMenuRoom) private var room
    @State private var anchor = Anchor()
    @State private var isPressed = false
    @State private var taps = MessageTaps()
    @State private var quickTaps = 0
    @AppStorage(QuickReaction.storageKey) private var quickReaction = QuickReaction.defaultKey

    @MainActor private final class Anchor {
        var rect = CGRect.zero
        var roomPosition: CGPoint?
        var environment: EnvironmentValues?
    }

    var body: some View {
        if menu == nil {
            content()
        } else {
            content()
                .sinksUnderHold(isPressed, to: isCompact ? Theme.Size.menuHoldScaleWide : Theme.Size.menuHoldScale)
                .onGeometryChange(for: CGRect.self) { $0.frame(in: .named(MessageMenu.space)) } action: {
                    anchor.rect = $0
                    anchor.roomPosition = room?.position
                }
                .background { EnvironmentTap { [anchor] in anchor.environment = $0 } }
                .modifier(LeavesGapWhileLifted(id: message.id))
                #if os(iOS)
                .overlay {
                    MessageHold(duration: Theme.Timing.menuLift, onPressingChanged: { isPressed = $0 }, onHold: open)
                }
                #else
                .onLongPressGesture(minimumDuration: Theme.Timing.menuLift, perform: open,
                                    onPressingChanged: { isPressed = $0 })
                .overlay { RightClickCatcher(perform: open) }
                #endif
                .simultaneousGesture(TapGesture(count: 2).onEnded {
                    taps.double()
                    guard let onReaction else { return }
                    quickTaps += 1
                    onReaction(quickReaction)
                })
                .sensoryFeedback(.impact(weight: .medium), trigger: quickTaps)
                .accessibilityActions {
                    if onReaction != nil {
                        Button(action: open) { Text(Strings.Message.Menu.moreReactions) }
                    }
                    ForEach(sections.flatMap(\.actions).filter { $0.manner != .fact }) { action in
                        Button(action: action.perform) { Text(action.title) }
                    }
                }
                .environment(\.messageTaps, taps)
                .onDisappear {
                    taps.cancel()
                    if menu?.presentation?.id == message.id { menu?.dismiss() }
                }
        }
    }

    private func open() {
        guard let menu, !anchor.rect.isEmpty else { return }
        taps.suppress()
        var rect = anchor.rect
        if let then = anchor.roomPosition, let now = room?.position {
            rect = rect.offsetBy(dx: now.x - then.x, dy: now.y - then.y)
        }
        var environment = anchor.environment ?? EnvironmentValues()
        environment.bubbleIsLifted = true
        menu.present(MessageMenuPresentation(
            id: message.id, anchor: rect, isOwn: !isCompact && message.isOwn,
            canReact: onReaction != nil, mine: Set(message.reactions.filter(\.isMine).map(\.key)),
            content: AnyView(content().allowsHitTesting(false).environment(\.self, environment)),
            isPicture: isPicture, room: room, sections: sections,
            onReaction: { onReaction?($0) }
        ))
    }
}
#endif
