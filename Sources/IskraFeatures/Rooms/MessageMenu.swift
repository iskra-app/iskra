import SwiftUI
#if !ISKRA_X_STANDALONE
import IskraCore
#endif
import IskraDesign

/// The menu a long press on a message opens — ours, drawn by us, rather than the system's.
///
/// This is the second time this app has drawn its own message menu, and the first attempt is
/// worth knowing about because the reasons it was thrown away are the things this one has to
/// get right. It was a quarter-second press opening a *popover*: no lift, no dim, none of the
/// system's animation, and a menu that looked like a menu from a different app. Going back to
/// `.contextMenu` bought all of that back for nothing.
///
/// What `.contextMenu` cannot do is the two things this menu exists for:
///
/// - **A menu with nothing in it that we did not put there.** On iOS 27 the system adds its own
///   items to a context menu — "Ask Siri" among them — and there is no API to decline. A
///   message in an end-to-end encrypted conversation is the last place in this app that should
///   grow a button offering to send its contents somewhere else.
/// - **Any emoji, not six.** A `ControlGroup` of six buttons is the whole of what a system menu
///   will show side by side. The "+" here opens the rest — see `EmojiCatalog`.
///
/// So the menu is ours again, and this time it is the system's *shape*: the conversation
/// darkens and goes soft behind it, the message itself lifts off the page and stays legible
/// while you choose, the bar of emoji and the column of verbs arrive on a spring around it.
/// Liquid Glass on both, which is allowed and is in fact exactly what the material is for —
/// this is the navigation layer floating over content, not a skin on the content itself (see
/// `IskraDesign/Glass.swift`). The lifted message underneath is left as it always was: an
/// opaque bubble, because it is still content.
///
/// The pieces:
///
/// - `MessageMenuPresenter` — the one open menu, held above the whole app so the lifted message
///   is not trapped inside the scroll view it came from.
/// - `MessageMenuLayout` — where the thing goes on screen. Pure arithmetic, and tested.
/// - `MessageMenuHost` — what goes *around* a bubble: the press that opens it, the right-click
///   on a Mac, and the confirmations the items lead to.
/// - `MessageMenuOverlay` — the drawing of it.
enum MessageMenu {
    /// The coordinate space every anchor is measured in, installed by `messageMenuLayer()` at
    /// the root of the app. A message reports where it is in *this* space, so the overlay can
    /// put a copy of it in exactly the same place before lifting it.
    static let space = "iskra.messageMenu"

    /// Between the message and the things around it.
    static let gap = Theme.Spacing.close

    /// And between the whole arrangement and the edge of the screen.
    static let margin = Theme.Spacing.roomy

}

/// How far a conversation has moved since SwiftUI last measured it — the one thing SwiftUI's
/// geometry cannot see.
///
/// A message reports where it stands through `onGeometryChange`, and SwiftUI re-takes that when
/// the message moves *inside SwiftUI* — a scroll, a relayout — and not when the UIKit view hosting
/// the whole conversation moves. A room is pushed: its hosting view starts a screen's width to the
/// right and slides in, every row was measured at the start of that slide, and nothing measured it
/// again until the first scroll. A message held before then was "standing" past the right edge,
/// and the menu lifted it from there — it flew in from beyond the edge instead of rising from its
/// place.
///
/// So the probe answers one question, and it is a *difference*: where UIKit has the conversation
/// now, against where UIKit had it when the message last measured itself (`MessageActions`
/// notes it down in the same breath). Most of the time that is nothing, and the message's own
/// measurement is used untouched, exactly as before.
///
/// Two attempts to use UIKit's numbers *outright* failed, and the reason is worth keeping. UIKit
/// and SwiftUI do not agree on where things are in absolute terms: measured on a phone, a probe
/// behind the root of the app was 62 points down by UIKit — the status bar — and at the very top
/// of the window by SwiftUI, and before that, a probe on the message itself sat inside a list that
/// is turned upside down (`flippedForTimeline`). Each time the lifted copy appeared away from the
/// gap it left and flew to it. A difference of two UIKit readings of the same view cannot carry
/// any such disagreement, whatever it turns out to be.
@MainActor
final class WindowProbe {
    #if os(iOS)
    fileprivate weak var view: UIView?
    #endif

    /// Where UIKit has the conversation right now, in its window. Only ever compared with another
    /// reading of itself — see above. Nil on a Mac, where nothing slides under SwiftUI.
    var position: CGPoint? {
        #if os(iOS)
        guard let view, view.window != nil else { return nil }
        return view.convert(CGPoint.zero, to: nil)
        #else
        return nil
        #endif
    }

    /// How far the conversation is scrolled, and the way to scroll it, handed in by the room — so
    /// that it can follow a long message being read in the menu. See `MessageMenuPresenter.follow`.
    var scrollOffset: () -> CGFloat = { 0 }
    var scroll: (CGFloat) -> Void = { _ in }
}

#if os(iOS)
/// The view a `WindowProbe` asks. Invisible, deaf to touches, and laid out behind the
/// conversation, so it moves with it.
private struct WindowProbeView: UIViewRepresentable {
    let probe: WindowProbe

    func makeUIView(context: Context) -> UIView {
        let view = UIView()
        view.isUserInteractionEnabled = false
        view.backgroundColor = .clear
        probe.view = view
        return view
    }

    func updateUIView(_ view: UIView, context: Context) {
        probe.view = view
    }
}
#endif

// MARK: - What is in the menu

/// One line of the menu.
struct MessageMenuAction: Identifiable {
    enum Manner {
        case ordinary
        /// Red, and at the bottom: deleting, reporting, blocking.
        case destructive
        /// Not a button at all — a line that says something. When the message was sent, when it
        /// was taken back. Drawn quiet and left unpressable, because there is nothing to press.
        case fact
    }

    let id = UUID()
    let title: LocalizedStringResource
    let systemImage: String
    var manner: Manner = .ordinary
    var perform: () -> Void = {}
}

/// A run of lines with a rule under it — the same grouping a `Section` gives a system menu.
struct MessageMenuSection: Identifiable {
    let id = UUID()
    let actions: [MessageMenuAction]
}

/// One open menu, and everything it needs to draw itself.
struct MessageMenuPresentation: Identifiable {
    /// The message's own ID, so re-presenting the same message is the same presentation and
    /// the animation does not start over.
    let id: String

    /// Where the message is on screen, in `MessageMenu.space`.
    let anchor: CGRect

    /// Which side of the conversation it is anchored to. The menu opens under the same edge,
    /// so it reads as belonging to the message rather than to the screen.
    let isOwn: Bool

    /// Whether the bar of emoji is offered at all. A deleted message keeps its menu — the two
    /// dates at the foot of it are the only things left that anybody presses it to ask — but a
    /// reaction on a redacted event is a 👍 under the words "message deleted". See
    /// `Message.canReact`.
    let canReact: Bool

    /// The emoji this person has already left on the message, so the bar can show them lit and
    /// pressing one of them takes it back.
    let mine: Set<String>

    /// The message, exactly as the conversation draws it. Handed over as a closure's result
    /// rather than snapshotted: what lifts off the page is the real view, so a video note goes
    /// on playing and a picture is a picture rather than a photograph of one.
    let content: AnyView

    /// Whether the message is a picture — a photo, a video, a sticker, a round video, a map —
    /// and so is *scaled* to fit when the menu has less height for it than it had in the
    /// conversation, rather than scrolled inside that height.
    ///
    /// Scrolling is right for words: a shrunken page of text is unreadable, and reading it is
    /// often why the menu was opened. A picture is the other way round — a smaller photo is still
    /// the whole photo, and a photo cut off at the bottom of a box that scrolls is not. And there
    /// is a second reason, which is how the bug looked: a picture is sized against its container
    /// (`containerRelativeFrame`), and inside the scroll view that container is the scroll view,
    /// so the photo came up at half the window's height in a bubble still the size of the old one.
    var isPicture = false

    /// The conversation the message is in, which follows it while it is scrolled in the menu.
    var room: WindowProbe?

    let sections: [MessageMenuSection]

    let onReaction: (String) -> Void
}

/// The one menu that is open, if any.
///
/// Held by `messageMenuLayer()` at the root of the app rather than by the row, and that is the
/// whole reason this type exists. A menu drawn by the row would be drawn *inside* the scroll
/// view: clipped by it, scrolling with it, and unable to darken the toolbar above it. Lifting
/// the message means lifting it out of the list, which means somebody above the list has to be
/// holding it.
@MainActor
@Observable
final class MessageMenuPresenter {
    private(set) var presentation: MessageMenuPresentation?

    /// Bumped every time a menu opens, purely to knock the phone — `sensoryFeedback` fires on a
    /// change, and "a menu opened" is otherwise not one when the value it is watching is an
    /// optional that was already non-nil.
    private(set) var lifts = 0

    /// The message that is out of its place in the conversation — the one whose row is drawn
    /// empty, because it is in the menu.
    ///
    /// Not the same as `presentation?.id`, and the difference is the landing. Telegram does not lay
    /// a copy of the message over the original; it *takes the message out* of the list, and the
    /// list has a gap where it was until it comes back. Here the thing in the menu is a second
    /// drawing of the same message (SwiftUI cannot move one view between two parents), so the
    /// original is hidden while it is away — and hidden for exactly as long as the trip home
    /// takes, not merely while the menu is open. Shown again the moment the menu closed, it would
    /// stand in its place while the copy was still flying back to it: two of the same message for
    /// a third of a second, which is the very thing this is here to stop.
    private(set) var liftedID: String?

    /// Whether the message has *arrived* in the menu — the one number the whole flight runs on.
    ///
    /// False, the overlay draws the arrangement with the message standing exactly where it stood
    /// in the conversation: the bar folded into its corner, the verbs folded into theirs, the
    /// curtain clear. True, everything is where the menu wants it. Opening is two steps: the menu
    /// appears in the first state, and a frame later this is sprung to true; closing springs it
    /// back, and only when the message has landed is the presentation let go.
    ///
    /// It used to be a `.transition` on the arrangement, and a transition is a promise SwiftUI
    /// keeps only for the view that is actually inserted. Here that view was a container *around*
    /// the arrangement, the transition sat on its child, and SwiftUI quietly did not run it — so
    /// the menu simply appeared, with the message already at its destination: no flight at all,
    /// which is the whole of what Telegram's menu is. A plain value being animated has nothing to
    /// be quietly not run.
    private(set) var isOut = false

    /// Whether what is *on* the menu's glass — the emoji, the verbs — has appeared. A beat after
    /// `isOut`, so the glass opens empty and is then filled: see `Theme.Timing.menuFills`.
    private(set) var isFilled = false

    /// Whether the message is on its way home — the menu is still drawn, but it is going.
    private var isClosing = false

    /// How much further the flight home has to go because the conversation could not follow the
    /// message all the way: the newest message has nothing below it to scroll to. See `follow`.
    private(set) var landingDrift: CGFloat = 0

    /// Where the conversation stood when the menu opened, and how far the message has been
    /// scrolled from where it opened, up being positive.
    private var conversationStart: CGFloat = 0
    private var followed: CGFloat = 0

    /// A long message is being scrolled in the menu, and the conversation behind it goes the same
    /// way by the same distance — so the menu closes on the place that was being read, and not on
    /// the place where the menu was opened.
    func follow(_ distance: CGFloat) {
        guard !isClosing, let room = presentation?.room else { return }
        followed = distance
        room.scroll(conversationStart - distance)
    }

    func present(_ presentation: MessageMenuPresentation) {
        guard self.presentation?.id != presentation.id || isClosing else { return }
        lifts += 1
        isClosing = false
        landingDrift = 0
        followed = 0
        conversationStart = presentation.room?.scrollOffset() ?? 0

        // All of it without animation: the row empties in the same frame the copy appears over
        // it, standing exactly in its place, so there is never a frame with both and never one
        // with neither.
        var still = Transaction()
        still.disablesAnimations = true
        withTransaction(still) {
            liftedID = presentation.id
            isOut = false
            isFilled = false
            self.presentation = presentation
        }

        // And then it flies — a frame later, so that the place it flies *from* has been drawn
        // once. Set in the same frame, SwiftUI would see only the destination.
        let id = presentation.id
        Task { @MainActor [weak self] in
            try? await Task.sleep(for: Theme.Timing.aFrame)
            guard let self, self.presentation?.id == id, !self.isClosing else { return }
            withAnimation(Theme.Timing.menuOpens) { self.isOut = true }

            // And once the glass is mostly open, what goes on it.
            try? await Task.sleep(for: Theme.Timing.menuFills)
            guard self.presentation?.id == id, !self.isClosing else { return }
            withAnimation(Theme.Timing.menuContentShows) { self.isFilled = true }
        }
    }

    func dismiss() {
        guard presentation != nil, !isClosing else { return }
        isClosing = true
        let id = presentation?.id

        if followed != 0, let room = presentation?.room {
            landingDrift = followed - (conversationStart - room.scrollOffset())
        }

        withAnimation(Theme.Timing.menuCloses) {
            isOut = false
            isFilled = false
        } completion: { [weak self] in
            // Only if nothing else has been lifted in the meantime — a second message pressed
            // while the first was still on its way home owns the menu, and the gap, now.
            guard let self, self.isClosing, self.presentation?.id == id else { return }
            self.isClosing = false
            self.presentation = nil
            self.liftedID = nil
        }
    }
}

public extension EnvironmentValues {
    /// The message menu, installed once at the root of the app. Nil is not a state the app is
    /// ever in — see `messageMenuLayer()` — but it is left optional so a preview of a single
    /// row is not a crash.
    @Entry internal var messageMenu: MessageMenuPresenter?

    /// The conversation a message is in, for correcting its measurement by how far the
    /// conversation has moved since — see `WindowProbe`. Nil outside one, and then there is
    /// nothing to correct.
    @Entry internal var messageMenuRoom: WindowProbe?
}

// MARK: - Where it goes

/// Working out where on screen the lifted message, the bar above it and the list below it go.
///
/// Pure arithmetic, in its own type, because it is the part of a context menu that is actually
/// *hard* — everything else is a rounded rectangle. There are four things it has to be true of
/// at once: the message should stay as near as possible to where the finger left it, the whole
/// column has to fit between the safe areas, a message taller than the screen has to scroll
/// rather than push the menu off the bottom, and the menu has to open under the edge the
/// message is anchored to — at one width, which is deliberately not the pressed message's.
/// Being a struct of numbers, it can be tested — see
/// `MessageMenuLayoutTests`.
struct MessageMenuLayout: Equatable {
    /// Top-left of the whole arrangement, in `MessageMenu.space`.
    var origin: CGPoint

    /// How wide the arrangement is. One number for every message in the app — see
    /// `Theme.Size.menuWidth` — and only ever narrowed, on a screen too narrow to hold it.
    ///
    /// It used to grow to the width of the message, so that a menu under a long paragraph came
    /// out wide and the same menu under "ок" came out narrow. The verbs in it are identical
    /// either way, which is the argument: a menu whose width is set by the thing it was opened
    /// on is a different shape every time it opens, and the eye has to find the same six words
    /// in a new place on each press. Fixed, the list is somewhere the hand already knows — and
    /// the lifted message above it is still free to be as wide as it is, because it is given
    /// its own width and not this one (see `MessageMenuOverlay.lifted`).
    var width: CGFloat

    /// How wide the grid of every emoji is, when the "+" has opened it. Wider than the rest of
    /// the menu — it is a grid and not a column of words, see `Theme.Size.emojiPanelWidth` — and
    /// never wider than the screen has room for. Fixed for the same reason `width` is.
    var emojiWidth: CGFloat

    /// And how far it has to slide to stay on screen at that width.
    ///
    /// The panel hangs from the same edge as everything else in the menu — the message's right
    /// if the message is yours, its left if it is not — so a panel half again as wide as the
    /// column grows away from that edge, and on a message near the far side of the screen it
    /// grows straight off it. This is the correction, measured from where the panel would
    /// naturally sit, and it is zero for every message that is not near an edge.
    var emojiOffset: CGFloat

    /// The bar of six, which is as wide as its seven cells and no wider — see `ReactionBar`.
    ///
    /// It used to be stretched to the panel's width, which spread six emoji across 360 points
    /// with a thumb's width of nothing between each pair: a row of separate buttons rather than
    /// one strip of reactions. Hugging its cells, it reads as the strip it is.
    var barWidth: CGFloat

    /// And its slide back onto the screen, worked out exactly as `emojiOffset` is.
    var barOffset: CGFloat

    /// How tall the lifted message is allowed to be. Its own height, unless it is a very long
    /// message on a very short screen — and then it keeps its size and *scrolls* inside this
    /// height, rather than being shrunk to fit, which is what it used to do. A shrunken page of
    /// text is a page nobody can read, and reading it is often why the menu was opened.
    var contentHeight: CGFloat

    /// How far down a long message opens in that height: as far as keeps the words where they
    /// stood in the conversation. Pressed in the middle of a message taller than the screen, it
    /// opens on the part that was being read, and not at its first line, which is off the screen.
    var contentOffset: CGFloat = 0

    /// The most the list of actions may take. Beyond that it scrolls — a menu with eleven items
    /// on an iPhone SE with a tall message above it is a real arrangement, not a hypothetical.
    var listMaxHeight: CGFloat

    /// How far the lifted message is from where it stood in the conversation — the distance the
    /// whole arrangement travels on its way in and back on its way out.
    ///
    /// Telegram does not fade a menu up over the message it is about; it *picks the message up*:
    /// the bubble leaves its place in the list and springs to wherever the menu needs it, the verbs
    /// growing out of its corner as it goes, and on closing it springs back down into the gap it
    /// left. Most of the time this is nothing at all — the menu puts the message exactly where it
    /// was — and it is a real distance only for a message near the top or bottom of the screen,
    /// which is exactly the one that otherwise appeared to jump.
    var lift: CGSize = .zero

    /// A message is never given less height than this. Past it the window onto the message is too
    /// small to read through,
    /// and an unreadable message with a menu under it is worse than a menu that scrolls.
    static let leastContentHeight: CGFloat = Theme.Size.menuRow * 2

    /// - Parameters:
    ///   - anchor: where the message is, in `MessageMenu.space`.
    ///   - region: the part of the window the menu may use — the safe area, in that same space.
    ///     Taking a rectangle rather than a size and a set of insets is what makes the sums
    ///     below plain arithmetic: everything is in one space, and the answer comes back in the
    ///     region's own coordinates, ready to be offset from its top-left corner.
    static func resolve(anchor rect: CGRect,
                        region: CGRect,
                        isOwn: Bool,
                        aboveHeight: CGFloat,
                        listHeight: CGFloat,
                        barWidth: CGFloat = Theme.Size.emojiPanelWidth,
                        isPicture: Bool = false) -> MessageMenuLayout {
        let gap = MessageMenu.gap
        let margin = MessageMenu.margin

        let anchor = rect.offsetBy(dx: -region.minX, dy: -region.minY)
        let container = region.size

        // One width, whatever was pressed. Narrowed only where the screen cannot hold it.
        let width = min(Theme.Size.menuWidth, max(0, container.width - margin * 2))

        let top = margin
        let bottom = container.height - margin
        let available = max(0, bottom - top)

        // The message gives first. It is the one part of the column whose height is not a
        // decision — the bar is a bar and the verbs are the verbs, but a message is however
        // long somebody wrote it.
        let roomForContent = available - aboveHeight - listHeight - gap * 2
        let allowed = max(leastContentHeight, roomForContent)
        let contentHeight = min(anchor.height, allowed)

        // And only when the message has given everything it can does the list start scrolling.
        let listMaxHeight = max(Theme.Size.menuRow,
                                min(listHeight, available - aboveHeight - contentHeight - gap * 2))
        let columnHeight = aboveHeight + gap + contentHeight + gap + listMaxHeight

        // Vertically: where the message already is, moved only as far as it has to be.
        let wanted = anchor.minY - aboveHeight - gap
        let lowest = bottom - columnHeight
        let y = lowest > top ? min(max(wanted, top), lowest) : top

        // Horizontally: under the edge the message hangs from — its right if it is yours, its
        // left if it is not — and never past the margin.
        let wantedX = isOwn ? anchor.maxX - width : anchor.minX
        let furthestX = max(margin, container.width - margin - width)
        let x = min(max(wantedX, margin), furthestX)

        // The emoji grid, which is the one part of the menu that is wider than the rest. Same
        // anchored edge, same margins — only the width differs, so the sum is the same sum.
        func overhang(_ wide: CGFloat) -> (width: CGFloat, offset: CGFloat) {
            let fitted = min(wide, max(0, container.width - margin * 2))
            let wantedX = isOwn ? x + width - fitted : x
            let furthestX = max(margin, container.width - margin - fitted)
            return (fitted, min(max(wantedX, margin), furthestX) - wantedX)
        }
        let emoji = overhang(Theme.Size.emojiPanelWidth)
        let bar = overhang(barWidth)

        // Where the lifted message ends up, against where it was. It sits under the bar when there
        // is one (and the gap after it), and it hangs from its own edge of the column — its right if
        // it is yours, its left if it is not — so that is the edge measured.
        let liftedY = y + (aboveHeight > 0 ? aboveHeight + gap : 0)
        let liftedEdge = isOwn ? x + width : x
        let anchorEdge = isOwn ? anchor.maxX : anchor.minX

        // A picture is scaled to fit rather than scrolled, so it has no such thing as a way down.
        let contentOffset = contentHeight < anchor.height && !isPicture
            ? min(max(0, liftedY - anchor.minY), anchor.height - contentHeight)
            : 0

        return MessageMenuLayout(origin: CGPoint(x: x, y: y),
                                 width: width,
                                 emojiWidth: emoji.width,
                                 emojiOffset: emoji.offset,
                                 barWidth: bar.width,
                                 barOffset: bar.offset,
                                 contentHeight: contentHeight,
                                 contentOffset: contentOffset,
                                 listMaxHeight: listMaxHeight,
                                 lift: CGSize(width: anchorEdge - liftedEdge,
                                              height: anchor.minY + contentOffset - liftedY))
    }
}

// MARK: - The layer

extension View {
    /// Installs the message menu above the whole app: the coordinate space anchors are measured
    /// in, the presenter rows report to, and the overlay the menu is drawn in.
    ///
    /// It goes on once, at the root — `IskraRootView` — and not on the room. On the room it
    /// would be inside the navigation stack, so the lifted message would stop at the toolbar
    /// and the conversation behind it would darken while the bar above it stayed bright.
    func messageMenuLayer() -> some View {
        modifier(MessageMenuLayer())
    }
}

extension View {
    /// Marks the conversation the messages are in, so that a message lifted while it is still
    /// sliding into place is lifted from where it really is — see `WindowProbe`. `scrollOffset`
    /// and `scroll` are how the conversation follows a long message scrolled in the menu.
    func messageMenuRoom(scrollOffset: @escaping () -> CGFloat,
                         scroll: @escaping (CGFloat) -> Void) -> some View {
        modifier(MessageMenuRoom(scrollOffset: scrollOffset, scroll: scroll))
    }
}

private struct MessageMenuRoom: ViewModifier {
    let scrollOffset: () -> CGFloat
    let scroll: (CGFloat) -> Void

    @State private var probe = WindowProbe()

    func body(content: Content) -> some View {
        content
            #if os(iOS)
            .background { WindowProbeView(probe: probe) }
            #endif
            .environment(\.messageMenuRoom, probe)
            .onAppear {
                probe.scrollOffset = scrollOffset
                probe.scroll = scroll
            }
    }
}

private struct MessageMenuLayer: ViewModifier {
    @State private var presenter = MessageMenuPresenter()

    func body(content: Content) -> some View {
        content
            .environment(\.messageMenu, presenter)
            .coordinateSpace(.named(MessageMenu.space))
            .overlay { MessageMenuOverlay(presenter: presenter) }
    }
}

#if !ISKRA_X_STANDALONE
extension Message {
    /// See `MessageMenuPresentation.isPicture`.
    var isPicture: Bool {
        switch kind {
        case .image, .sticker, .video, .videoNote, .location: true
        default: false
        }
    }
}
#endif
