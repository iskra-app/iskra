import SwiftUI
import IskraDesign

#if os(macOS)
/// The right-click, which SwiftUI has no gesture for.
///
/// `.contextMenu` is the only thing in SwiftUI that answers to a secondary click, and a
/// secondary click is the whole way a Mac user opens a menu — so the one place this app still
/// has to reach into AppKit is here. It is a transparent view laid over the message that
/// refuses every event it is offered *except* a right-click: `hitTest` returning nil is what
/// lets a left click, a drag, a scroll and a double tap pass straight through to the message
/// underneath as though this were not here at all.
struct RightClickCatcher: NSViewRepresentable {
    let perform: () -> Void

    func makeNSView(context: Context) -> Catcher {
        let view = Catcher()
        view.perform = perform
        return view
    }

    func updateNSView(_ view: Catcher, context: Context) {
        view.perform = perform
    }

    final class Catcher: NSView {
        var perform: () -> Void = {}

        override func hitTest(_ point: NSPoint) -> NSView? {
            switch NSApp.currentEvent?.type {
            case .rightMouseDown, .rightMouseUp, .rightMouseDragged: super.hitTest(point)
            default: nil
            }
        }

        override func rightMouseDown(with event: NSEvent) {
            perform()
        }
    }
}
#endif

/// Dragging a message toward the middle of the screen to answer it.
///
/// This one *does* go on the whole row rather than on the bubble, and that is the reason it is
/// not part of `MessageActions`: the thing that moves under the finger is the message and
/// everything that belongs to it — the face beside it, the clock — and a bubble sliding out
/// from under its own avatar would read as a bug.
///
/// **Simultaneous, and that is the whole of why the conversation scrolls.** This was `.gesture(_:)`,
/// with a `minimumDistance` and a direction check, and the comment here said that kept it out of
/// the way of scrolling. It did not, and the two guards are why it looked as though it should.
///
/// `minimumDistance` postpones *recognition*; it does not restrict it to a direction. Eighteen
/// points in any direction at all — straight down the screen included — and this gesture has
/// recognised, which in SwiftUI means the enclosing scroll view's pan has lost the touch to it.
/// The direction check then runs, decides the drag is vertical, and declines to move the row: so
/// the message stays still, the list stays still, and the finger is holding a conversation that
/// cannot be scrolled. The check was reading the right number one step too late — by then the
/// question it answers has already been decided against the scroll view.
///
/// Simultaneous recognition never poses the question. The pan scrolls whenever the finger goes
/// down the screen, this gesture runs alongside it, and the direction check keeps its original job:
/// deciding whether the *row* moves. Which of the two owns a drag is now latched on the first
/// movement, so a swipe that starts vertical stays the scroll view's for its whole length.
///
/// The row is inset from the screen edge (avatar, margins) so the incoming-message swipe does not
/// start where the system's back-edge gesture lives — a thing to confirm on a device, where that
/// gesture actually exists.
struct SwipeToReply: ViewModifier {
    let canReply: Bool

    /// Which way the message gives when it is pulled.
    ///
    /// A message is dragged *toward the middle of the screen*, away from the side it is anchored
    /// to — so in the bubble layout your own message, sitting on the right, gives to the leading
    /// edge, and everybody else's gives to the trailing one. It is handed in rather than read off
    /// `isOwn`, because the compact layout anchors every message to the same side and there the
    /// answer is the same for all of them, your own included.
    let dragsToward: HorizontalEdge

    let onReply: () -> Void
    var enabled = true

    /// How far the row has been dragged toward the centre, and whether that drag has passed the
    /// point where letting go fires the reply. The offset springs back either way — the swipe is a
    /// shortcut that quotes the message, not a thing that flies off the screen.
    @State private var dragOffset: CGFloat = 0
    @State private var isArmed = false

    /// Bumped when the drag crosses the threshold, so the knock lands exactly once per swipe.
    @State private var haptic = 0

    /// Whose drag this is, decided once on the first movement and held until the finger lifts.
    ///
    /// Asked afresh on every event — which is what it was — the answer can change mid-drag: a
    /// finger that starts down the screen and curls sideways would begin scrolling the conversation
    /// and then start dragging a message out of it at the same time. A swipe is one act, and which
    /// act it is is settled by how it starts.
    @State private var isScrolling: Bool?

    /// The distance past which letting go replies.
    private static let threshold: CGFloat = 56

    func body(content: Content) -> some View {
        if enabled, canReply {
            content
                .offset(x: dragOffset)
                // The arrow waits on the edge the message is coming away from, which is the
                // opposite of the one it moves toward.
                .background(alignment: dragsToward == .leading ? .trailing : .leading) { hint }
                .simultaneousGesture(gesture)
                #if os(macOS)
                .onHover { isHovered = $0; hoverChanged() }
                .onDisappear { stopListening() }
                #endif
                .sensoryFeedback(.impact(weight: .light), trigger: haptic)
                .animation(.spring(response: 0.3, dampingFraction: 0.7), value: dragOffset)
        } else {
            content
        }
    }

    /// The arrow that fades in behind the message as it is dragged — the visual promise that
    /// letting go now will reply.
    private var hint: some View {
        Image(systemName: "arrowshape.turn.up.left.fill")
            .font(.callout)
            .foregroundStyle(.secondary)
            .padding(.horizontal, Theme.Spacing.normal)
            .opacity(min(1, Double(abs(dragOffset)) / Self.threshold))
            .scaleEffect(isArmed ? 1.1 : 0.9)
    }

    /// Moves the row by a drag's horizontal travel, toward the centre only, and arms the reply once
    /// it is far enough — the finger's drag on the phone and two fingers on a Mac's trackpad alike.
    private func follow(_ travel: CGFloat) {
        let directed = dragsToward == .leading ? min(0, travel) : max(0, travel)
        // Rubber-band: it gives, then resists, so it never flies to the edge.
        let capped = max(-Self.threshold * 1.6, min(Self.threshold * 1.6, directed))
        dragOffset = capped * 0.7

        let passed = abs(dragOffset) >= Self.threshold
        if passed != isArmed {
            isArmed = passed
            if passed { haptic += 1 }
        }
    }

    private func finish() {
        if isArmed { onReply() }
        isArmed = false
        dragOffset = 0
        isScrolling = nil
    }

    #if os(macOS)
    /// The pointer is over this message, and so a two-finger swipe on the trackpad is about it.
    @State private var isHovered = false
    @State private var scrollMonitor: Any?

    /// How far two fingers have travelled sideways in the swipe under way.
    @State private var swipeTravel: CGFloat = 0

    /// Two fingers on a trackpad are scrolling as far as AppKit is concerned, and no SwiftUI gesture
    /// hears them — so the message under the pointer listens for scrolling while the pointer is on
    /// it, and keeps listening until a swipe it took has ended, however far the row moved from under
    /// the pointer meanwhile. Vertical swipes and the momentum after one pass straight through to the
    /// conversation; a sideways one is this message's, the same rule the finger follows on the phone.
    private func hoverChanged() {
        if isHovered {
            guard scrollMonitor == nil else { return }
            scrollMonitor = NSEvent.addLocalMonitorForEvents(matching: .scrollWheel) { event in
                takes(event) ? nil : event
            }
        } else if isScrolling == nil {
            stopListening()
        }
    }

    /// Whether the event was this message's to take.
    private func takes(_ event: NSEvent) -> Bool {
        // A mouse wheel has no phases, and a swipe that is already over is coasting.
        guard event.hasPreciseScrollingDeltas, event.momentumPhase.isEmpty else { return false }

        if event.phase.contains(.began) {
            swipeTravel = 0
            isScrolling = nil
        }
        if event.phase.contains(.ended) || event.phase.contains(.cancelled) {
            let wasOurs = isScrolling == false
            finish()
            if !isHovered { stopListening() }
            return wasOurs
        }
        guard event.phase.contains(.changed) || event.phase.contains(.began) else { return false }

        if isScrolling == nil {
            guard event.scrollingDeltaX != 0 || event.scrollingDeltaY != 0 else { return false }
            isScrolling = abs(event.scrollingDeltaY) >= abs(event.scrollingDeltaX)
        }
        guard isScrolling == false else { return false }
        // `scrollingDelta` already follows the user's choice of natural scrolling, so the message
        // moves the way content under those fingers would.
        swipeTravel += event.scrollingDeltaX
        follow(swipeTravel)
        return true
    }

    private func stopListening() {
        if let scrollMonitor { NSEvent.removeMonitor(scrollMonitor) }
        scrollMonitor = nil
    }
    #endif

    private var gesture: some Gesture {
        DragGesture(minimumDistance: 18)
            .onChanged { value in
                // Only a mostly-horizontal drag toward the centre. A drag that is more vertical
                // than horizontal belongs to the scroll view — which is now free to take it, and
                // takes it whatever this gesture decides — and one heading for the edge is not a
                // reply either way.
                if isScrolling == nil {
                    isScrolling = abs(value.translation.height) >= abs(value.translation.width)
                }
                guard isScrolling == false else { return }
                follow(value.translation.width)
            }
            .onEnded { _ in finish() }
    }
}

extension View {
    /// A message going down under a held finger. With Reduce Motion it stays still: there the knock
    /// of the lift is the feedback.
    func sinksUnderHold(_ isPressed: Bool, to scale: CGFloat = Theme.Size.menuHoldScale) -> some View {
        modifier(SinksUnderHold(isPressed: isPressed, scale: scale))
    }

}

/// Keeps the environment a message is drawn in, so the menu can draw its copy in the same one.
///
/// A view of its own, behind the message, so that it is *this* body that re-runs when the
/// environment changes and not the message's — the box is written, nothing is redrawn.
struct EnvironmentTap: View {
    let keep: (EnvironmentValues) -> Void
    @Environment(\.self) private var environment

    var body: some View {
        // A write from a body, and harmless only because of where it goes: into a box SwiftUI is
        // not watching, so it changes nothing on screen and cannot start another pass. See
        // `MessageActions.anchor`.
        keep(environment)
        return Color.clear
    }
}

/// Empties a message's place in the conversation while the message itself is up in the menu.
///
/// A modifier that reads the presenter, rather than the row reading it, so that opening a menu
/// re-runs this small body on every message on screen and not every message's bubble.
private struct SinksUnderHold: ViewModifier {
    let isPressed: Bool
    let scale: CGFloat

    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    func body(content: Content) -> some View {
        content
            .scaleEffect(isPressed && !reduceMotion ? scale : 1)
            .animation(isPressed ? Theme.Timing.menuHoldSinks : Theme.Timing.menuHoldReleases, value: isPressed)
    }
}

struct LeavesGapWhileLifted: ViewModifier {
    let id: String

    @Environment(\.messageMenu) private var menu

    func body(content: Content) -> some View {
        let isAway = menu?.liftedID == id
        content
            .opacity(isAway ? 0 : 1)
            // Never faded: the gap opens in the frame the copy appears, and closes in the frame it
            // lands — a fade either way is a moment with two messages, or with none.
            .animation(nil, value: isAway)
    }
}
