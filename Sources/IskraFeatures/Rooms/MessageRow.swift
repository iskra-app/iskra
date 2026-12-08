import SwiftUI
import IskraCore
import IskraDesign

/// One message in the timeline.
struct MessageRow: View {
    let message: Message

    /// In a conversation with one other person there is no one to tell apart, so the
    /// avatar and the name above every incoming message are noise. In a room with
    /// several people they are the only way to know who said what, so they stay.
    let isOneToOne: Bool

    /// Everything the row can ask the conversation to do — see `MessageHandlers`, which is
    /// where each one is explained.
    var handlers = MessageHandlers()

    /// The "who reacted" list a held pill has opened — see `ReactionPill.onShowReactors`.
    @State private var reactorsRequest: ReactorsRequest?
    /// A finger is down on the bubble — see `MessageActions.isPressed`.
    @State private var isPressed = false

    /// Whether this message is currently pinned, which is the whole of what the menu item
    /// needs to know to say the right word.
    var isPinned: Bool = false

    /// Whether a date sits directly above this message, having already given it its air.
    ///
    /// Every row here pays for the gap above itself, which is the only arrangement that lets a
    /// run of one person's messages close up. A date is a row like any other, so the first
    /// message of a day was charged twice — the divider's own space and then its own — and the
    /// date ended up nearer the day it closes than the day it opens, whatever the divider asked
    /// for. See `DayDividerView`, which now owns both sides of that gap.
    var opensDay: Bool = false

    /// Whether a message appearing here is arriving *now*, and should be seen to arrive.
    ///
    /// False while the room is still filling itself in. Opening a conversation puts fifteen
    /// messages on the screen at once, and fifteen bubbles springing in together is not an
    /// arrival — it is the whole room twitching. What this exists for is the one message that
    /// lands in a conversation somebody is already reading: their own, going out, and the answer
    /// coming back. `RoomView` knows which of the two is happening and says so.
    ///
    /// False unless said otherwise. An arriving row starts with no height and claims it as it lands
    /// (`MessageArrival`), so a row built anywhere that never runs the landing — a snapshot, a
    /// preview — would be built flat. A row arrives only when somebody who knows says it does.
    var arrivesAnimated: Bool = false

    /// Whether the conversation has just jumped *to* this message, and it is briefly lit so that
    /// the eye can find it.
    ///
    /// The scroll alone is not an answer. Pressing a quote lands the message somewhere in the
    /// middle of a screenful of other messages, all of them looking exactly like it, and the user
    /// is left to work out which of them they were sent to. Owned by `RoomView`, because it is a
    /// fact about the conversation — only one message in it is lit — and not about the row.
    var isHighlighted: Bool = false

    /// The wash that lights a message the conversation has just jumped to.
    @Environment(\.accent) private var accent

    /// Where a pressed face goes — the sender's page. See `EnvironmentValues.openProfile`.
    @Environment(\.openProfile) private var openProfile

    /// How wide the conversation is, measured by `RoomView` and handed down. A playing video
    /// note grows to fill it.
    ///
    /// The row used to measure *itself* for this, and that froze the app: a row is as wide as
    /// what is in it, and what was in it was being sized from the row's width — so every pass
    /// of the view graph rewrote the state that started the pass. See
    /// `EnvironmentValues.timelineWidth`.
    @Environment(\.timelineWidth) private var timelineWidth

    /// Whether this is a phone-shaped layout. A playing video note fills the width of a phone
    /// and merely doubles on a Mac or an iPad — see `playingDiameter`.
    @Environment(\.horizontalSizeClass) private var horizontalSizeClass

    /// The face beside a message, at whatever size the reader's text has grown it to.
    ///
    /// Read here and used in three places — the avatar itself, the blank column that indents the
    /// rest of a run under it, and the arithmetic that decides how wide a bubble may be — because
    /// they must be the *same* number. `Avatar` scales itself (see `TextScale`), and had these
    /// three gone on quoting the unscaled constant, the picture would have grown while the space
    /// reserved for it did not: every message after the first in a run would line up under nothing.
    @ScaledSize(Theme.Size.avatarSmall) private var avatarSize

    /// Who sent it is said by the side of the screen and, in a room, by the name above
    /// the bubble. Nothing else needs to repeat it.
    private var showsSender: Bool {
        !message.isOwn && !isOneToOne
    }

    /// What this message is dressed in — see `BubbleStyle`. In this timeline the answer is
    /// always one of the two bubbles; it is `CompactMessageRow` that has a third.
    private var style: BubbleStyle {
        message.isOwn ? .own : .incoming
    }

    var body: some View {
        bubbleRow
        // The emoji hang off the bubble (`reactions`), and this keeps them clear of the next message.
        .padding(.bottom, message.reactions.isEmpty ? 0 : Theme.Reaction.overhang)
        // The swipe takes the emoji with it. They sit on the bubble's foot, and a bubble pulled
        // out from under its own reactions left them hanging in the air where it had been.
        .swipeToReply(message,
                      dragsToward: message.isOwn ? .leading : .trailing,
                      onReply: handlers.onReply, enabled: handlers.allowsReply)
        .padding(.top, opensDay ? 0
                                : message.isContinuation ? Theme.Spacing.withinRun
                                                         : Theme.Spacing.betweenSenders)
        // Lit, when the conversation has just been sent here. The wash runs the full width of the
        // row and out into the margins the timeline keeps on either side — it is the *row* that
        // has been found, and a glow that stopped at the bubble's edge would be one more shape in
        // a column of shapes rather than a torch shone on one of them.
        //
        // The accent, faintly, and not a yellow of its own: this is the app pointing at something,
        // and the app points in one colour.
        .background {
            RoundedRectangle(cornerRadius: Theme.Radius.card, style: .continuous)
                .fill(accent.color.opacity(isHighlighted ? 0.16 : 0))
                .padding(.horizontal, -Theme.Spacing.close)
                .allowsHitTesting(false)
        }
        // Slower than a reaction, and it has to be: this one is meant to be *caught*, and a wash
        // that snapped on and off would be over before the eye arrived from the quote it was
        // pressed on. It fades out on its own — see `RoomView`, which is what puts the light out.
        .animation(.smooth(duration: Theme.Timing.reaction * 2), value: isHighlighted)
        // The one exception: the emoji under a message. They change the row's *height*, and a
        // row that jumps taller by a line of pills shoves every message below it at once — the
        // same shove the reader sees as the conversation twitching. So the pills grow in and out
        // and the row's height follows them. Scoped to the set of emoji and nothing else, so a
        // tick or an edit landing in the same pass is not caught by it.
        .animation(.smooth(duration: Theme.Timing.reaction), value: message.reactions.map(\.key))
        // And the row's height with them, which the line above cannot do: an implicit animation
        // moves what is inside the row, and the list around it still jumped by a line of pills.
        .animatesHeight(when: message.reactions.map(\.key))
        // Nothing else about a message is animated *from here*, and that is the rule rather than
        // an omission. A message arrives once; after that it only ever *changes* — an edit
        // rewrites it, a redaction replaces it with the grey line. Those are facts becoming true,
        // and a fact that eases into place asks the eye to watch a row the reader had finished
        // with. The one small exception carries its own scope: the delivery mark turns over in
        // place, clock to tick to eye, as Telegram's does — see `DeliveryTick`.
        //
        // The arrival, which is the one thing that does move, is `arrives` below. It is not a
        // `.transition`, and that is the point of it.
        .arrives(arrivesAnimated, outgoing: message.isOwn)
    }

    // MARK: - The bubble, and what can be done to it

    /// One sentence for VoiceOver, unless there is a button inside the message that flattening
    /// would swallow — see `Message.hasPressableContent`. The emoji on the bubble's corner are
    /// such buttons: flattened, a blind user would be the only one who could not press them.
    ///
    /// One view with two settings, never an `if`: two branches are two views, and the first emoji
    /// arriving would rebuild the row and arrive without its scale.
    private var bubbleRow: some View {
        let isOneSentence = !message.hasPressableContent && message.reactions.isEmpty

        return bubbleRowContent
            .accessibilityElement(children: isOneSentence ? .combine : .contain)
            .accessibilityLabel(Text(verbatim: message.spokenLabel), isEnabled: isOneSentence)
    }

    private var bubbleRowContent: some View {
        HStack(alignment: .bottom, spacing: Theme.Spacing.close) {
            if message.isOwn {
                Spacer(minLength: emptyColumn)
                // The clock sits on the outside of the bubble — away from the edge the
                // conversation is anchored to — so a column of times lines up quietly
                // beside the messages instead of cutting between them.
                if hasClockColumn { timestamp }
            }

            // Only the last message in a run carries an avatar, at the foot of it — Telegram's:
            // the name opens the run and the face closes it, so the two are never on one bubble
            // unless the run is one message long. The rest keep an empty column of the same
            // width, so the whole run stands on one edge. The row is bottom-aligned, which is
            // what puts the face level with the bubble's last line rather than its first.
            if showsSender {
                if message.isContinued {
                    Color.clear.frame(width: avatarSize)
                } else {
                    // Pressing a face goes to the person — Telegram's. A button only where a room
                    // is there to open the page; in a peek it is a picture.
                    Avatar(name: message.senderName, url: message.senderAvatarURL,
                           size: Theme.Size.avatarSmall, seed: message.senderID)
                        .contentShape(.circle)
                        .onTapGesture { openProfile?(message.senderID) }
                        .accessibilityAddTraits(openProfile == nil ? [] : .isButton)
                        .accessibilityAction { openProfile?(message.senderID) }
                }
            }

            VStack(alignment: message.isOwn ? .trailing : .leading, spacing: Theme.Spacing.tight) {
                if showsSender && !message.isContinuation {
                    Text(message.senderName)
                        .font(.caption.weight(.medium))
                        .onWallpaperInk()
                        .padding(.leading, Theme.Spacing.close)
                        .onTapGesture { openProfile?(message.senderID) }
                        .accessibilityAddTraits(openProfile == nil ? [] : .isButton)
                        .accessibilityAction { openProfile?(message.senderID) }
                }

                if case let .failed(failure)? = message.delivery {
                    // The badge is centred on the bubble, not dropped onto its baseline
                    // like the clock. It is an alarm, not a footnote, and an alarm that
                    // lines up with the bottom edge of a tall bubble reads as belonging to
                    // the last line of text rather than to the whole message. Its own
                    // `HStack` is what buys that: the row around it stays bottom-aligned,
                    // so the clock is exactly where it was.
                    HStack(alignment: .center, spacing: Theme.Spacing.close) {
                        SendFailureBadge(failure: failure,
                                         onRetry: handlers.allowsRetry ? handlers.onRetry : nil,
                                         onSendAnyway: handlers.onSendAnyway,
                                         onDiscard: handlers.supportedActions.contains(.discard) ? handlers.onDiscard : nil)
                        actionableContent
                    }
                } else {
                    actionableContent
                }

                // The answers kept under it, a press away — see `ThreadLine`.
                if let thread = message.thread, let open = handlers.onOpenThread {
                    ThreadLine(thread: thread, onOpen: open)
                }
            }

            if !message.isOwn {
                if hasClockColumn { timestamp }
                Spacer(minLength: emptyColumn)
            }
        }
    }

    /// The bubble, with everything you can do to it hanging off it — see `MessageActions`, which
    /// is where the menu, the double tap and the confirmations live, and `MessageContent`, which
    /// is what is actually in it.
    private var actionableContent: some View {
        MessageContent(message: message,
                       style: style,
                       playingDiameter: playingDiameter,
                       onOpenReply: handlers.onOpenReply,
                       onVote: handlers.onVote)
            .uploadProgress(of: message, onCancel: handlers.onDiscard)
            // One of ours comes across from where it was typed — Telegram's send. See
            // `ComposerTravel`. On the bubble rather than the row, which spans the screen.
            .travelsFromComposer(arrivesAnimated && message.isOwn)
            .messageActions(message, isPinned: isPinned, handlers: handlers, isPressed: $isPressed)
            .environment(\.liftsReactions, true)
            // After the actions, so that a press on an emoji is the emoji's and a lifted message
            // goes up without them.
            // Scaled about the same centre as the bubble, being exactly its size.
            .overlay { reactions.sinksUnderHold(isPressed) }
            .overlay(alignment: message.isOwn ? .bottomTrailing : .bottomLeading) {
                if let stickerWidth {
                    let distance = stickerWidth + Theme.Spacing.close
                    timestamp
                        .offset(x: message.isOwn ? -distance : distance)
                        .allowsHitTesting(false)
                }
            }
    }

    /// How wide the sticker is, where the clock stands beside the sticker itself.
    ///
    /// A quote over a sticker is wider than the sticker, and the column they share is what the clock
    /// stands beside — so with a quote it stood across a gap as wide as the difference, next to
    /// nothing, with the transparency around the sticker adding to it. Laid over the message and
    /// moved out by the sticker's own width, it is the same distance from a sticker with a quote as
    /// from one without. Not while the failure badge is up: that takes the same place.
    private var stickerWidth: CGFloat? {
        guard case let .sticker(attachment) = message.kind, message.delivery?.hasFailed != true else { return nil }
        return StickerView.size(of: attachment).width
    }

    /// Whether the time stands outside the message, in the column beside it. A sticker has it laid
    /// over (`stickerWidth`), and a voice message carries it inside (`VoiceMessageView.marks`).
    private var hasClockColumn: Bool {
        if case .voice = message.kind { return false }
        return stickerWidth == nil
    }

    // MARK: - Reactions

    /// The emoji on the bubble's corner. There whether or not there is anything in it, or the first
    /// one would have nothing to scale up in.
    private var reactions: some View {
        BubbleReactions(message: message,
                        onToggle: handlers.onToggleReaction,
                        onShowReactors: handlers.loadReactors == nil ? nil : { key in
                            reactorsRequest = ReactorsRequest(filter: key)
                        },
                        allowChanges: handlers.supportedActions.contains(.react))
            .reactorsSheet($reactorsRequest, reactions: message.reactions, load: handlers.loadReactors,
                           loadReaders: handlers.loadReaders)
    }

    /// The time the message was sent, and — on your own messages — how far it has got.
    ///
    /// Beside the bubble rather than inside it: a time tucked into the corner of a
    /// bubble has to fight the last line of text for room, and loses that fight badly
    /// when the last line is long.
    private var timestamp: some View {
        // Dropped onto the bubble's baseline, so a column of times lines up with the last line
        // of each message rather than floating beside the middle of it.
        MessageMarks(message: message)
            .padding(.bottom, Theme.Spacing.tight)
    }

    /// The gap a message must leave on the far side of the conversation, so that a long one is
    /// visibly *from* somebody rather than a paragraph spanning the screen.
    ///
    /// It is what is left of the width once the message has taken the nine tenths it is allowed
    /// — and the clock, which stands outside the bubble but is part of the message all the
    /// same, is counted as the message's. So the gap is a *tenth of the conversation, less the
    /// clock's column*, and on a phone that arithmetic comes out at nothing: the clock is
    /// already wider than the tenth, and the column of times is itself the gap. That is the
    /// intended answer and not a degenerate one — 56pt of quiet beside a bubble is plenty on a
    /// screen 390pt wide, and it buys the bubble the room the flat 60pt was taking from it.
    /// On a Mac, where a tenth is a hundred points, the gap reappears and does the job it was
    /// written for.
    ///
    /// A video note is the exception. A playing note takes the whole width, and this floor is
    /// the one thing that would not let it: it is a *minimum*, so the row would honour it by
    /// pushing the clock off the screen rather than by drawing a smaller circle. There is
    /// nothing for the gap to protect here anyway — a circle is not a wall of text, and the
    /// shape says whose it is well enough on its own.
    ///
    /// Nothing at all until the conversation has been measured, which lasts one layout pass.
    private var emptyColumn: CGFloat {
        if case .videoNote = message.kind { return 0 }
        let byFraction = timelineWidth * (1 - Theme.Size.bubbleWidthFraction) - Theme.Size.clockColumn
        // And never more than a readable line: on a full-screen Mac or iPad window nine tenths of
        // the column is a line of a hundred and twenty characters.
        let byLine = timelineWidth - Theme.Size.clockColumn - Self.readableBubbleWidth
        return max(0, byFraction, byLine)
    }

    /// The widest a bubble may grow. A multiple of 4 like the rest; it belongs next to
    /// `Theme.Size.bubbleWidthFraction` and moves there with the design pass.
    private static let readableBubbleWidth: CGFloat = 560

    /// How big a video note goes while it plays.
    ///
    /// On a phone it takes the width of the conversation, because the conversation is the
    /// whole screen and there is nothing else there to look at. On a Mac or an iPad there is:
    /// the window is wide, the room list is beside it, and a circle stretched across all of
    /// that would be a face the size of a dinner plate with the chat cowering around it. So on
    /// a regular-width layout it simply doubles — big enough to watch, still a message in a
    /// conversation rather than a takeover.
    ///
    /// Never bigger than the room actually available, and never smaller than a resting circle:
    /// on a narrow window either of those would mean "growing" it into something smaller than
    /// it was.
    private var playingDiameter: CGFloat {
        let avatarColumn = showsSender ? avatarSize + Theme.Spacing.close : 0
        let available = timelineWidth - avatarColumn - Theme.Size.clockColumn

        let wanted = horizontalSizeClass == .compact
            ? available
            : min(available, Theme.Size.videoNote * Theme.Size.videoNoteGrowth)

        return max(Theme.Size.videoNote, wanted)
    }
}

/// A message's emoji on its bubble's corner — see `ReactionCluster`. In the conversation, and on the
/// copy the message menu lifts.
struct BubbleReactions: View {
    let message: Message
    let onToggle: (String) -> Void
    var onShowReactors: ((String) -> Void)?
    var allowChanges = true

    var body: some View {
        ReactionCluster(isOwn: message.isOwn) {
            ForEach(message.reactions) { reaction in
                ReactionPill(reaction: reaction,
                             tiltSeed: message.id + reaction.key,
                             onShowReactors: onShowReactors.map { show in { show(reaction.key) } }) {
                    onToggle(reaction.key)
                }
                .disabled(!allowChanges)
                // From nothing, and back to it: a reaction is a small event, and the one place in a
                // conversation that is allowed to pop. The fade hides the last speck of glass.
                .transition(.asymmetric(insertion: .scale(scale: 0.01),
                                        removal: .scale(scale: 0.01).combined(with: .opacity)
                                            .animation(Theme.Timing.reactionLeaves)))
            }
        }
        .animation(Theme.Timing.reactionPops, value: message.reactions.map(\.key))
    }
}

extension EnvironmentValues {
    /// Whether the message being acted on wears `BubbleReactions`, which the menu then lifts with
    /// it. Only the bubble timeline does: the compact one keeps its pills under the row.
    @Entry var liftsReactions: Bool = false
}

/// One emoji under a message, and how many people have left it.
///
/// A button, and a toggle: pressing one you have already left takes it back. No pill is
/// outlined and none is tinted: yours used to be filled in the accent colour and ringed in it,
/// and a row of those under a busy message was a row of coloured buttons shouting over the
/// words above them. A reaction is a footnote, and it should look like one.
///
/// Which are yours is still said, and said in weight rather than in colour — the same grey,
/// a tone heavier (`Color.ownReaction`). That reads at a glance in a row of pills and
/// disappears completely when you are not looking for it, which is the whole idea. The count
/// on top of it keeps the accent, so a busy reaction says "yours" twice; a reaction only you
/// have left, which has no count to draw, still says it once.
///
/// No glass. A reaction is content, it sits on content, and the HIG keeps Liquid Glass in
/// the navigation layer — see `IskraDesign/Glass.swift`.
struct ReactionPill: View {
    let reaction: MessageReaction
    /// Set, this is the bubble's circle of glass with the emoji leaning in it, and this is what the
    /// lean is worked out from. Nil, the flat pill of the compact column.
    var tiltSeed: String?
    /// Who left it, and who else left what — a hold on the pill, as in Signal. Nil where nobody can
    /// be asked (`MessageHandlers.loadReactors`), and then a hold does nothing.
    var onShowReactors: (() -> Void)?
    let onToggle: () -> Void

    @Environment(\.accent) private var accent

    /// A tap and a hold, and not a `Button`: a button takes the whole touch for itself, and a hold
    /// on one ends in its action as soon as the finger lifts — the reaction toggled under the list
    /// that was opened to look at it.
    var body: some View {
        face
            #if os(macOS)
            // The Mac's way of holding: a right-click on it opens the same list.
            .overlay {
                if let onShowReactors {
                    RightClickCatcher(perform: onShowReactors)
                }
            }
            #endif
            .onTapGesture(perform: onToggle)
            .onLongPressGesture {
                guard let onShowReactors else { return }
                holds += 1
                onShowReactors()
            }
            .sensoryFeedback(.impact(weight: .medium), trigger: holds)
            .accessibilityAction(.default, onToggle)
            .accessibilityActions {
                if let onShowReactors {
                    Button(action: onShowReactors) { Text(Strings.Message.Menu.reactors(reaction.count)) }
                }
            }
    }

    /// Counts holds that opened the list, only so the phone can answer each one.
    @State private var holds = 0

    @ViewBuilder
    private var face: some View {
        if let tiltSeed {
            circle(tilt: Theme.Reaction.tilt(for: tiltSeed))
        } else {
            pill
        }
    }

    /// One emoji in a circle. A number makes it a capsule, since it has to go somewhere. Yours is a
    /// tone heavier, as a pill is.
    private func circle(tilt: Double) -> some View {
        HStack(spacing: Theme.Spacing.tight) {
            Text(reaction.key)
                .font(.footnote)
                .rotationEffect(.degrees(tilt))

            if reaction.count > 1 {
                Text(reaction.count, format: .number)
                    .font(.caption2.weight(.semibold).monospacedDigit())
                    .foregroundStyle(.primary)
            }
        }
        .padding(.horizontal, reaction.count > 1 ? Theme.Spacing.close : 0)
        .frame(minWidth: Theme.Reaction.circle, minHeight: Theme.Reaction.circle)
        .contentGlass(in: .capsule,
                      tint: reaction.isMine ? Color.primary.opacity(Theme.Reaction.mineTint) : nil,
                      interactive: true)
        .contentShape(.capsule)
    }

    private var pill: some View {
        Group {
            HStack(spacing: Theme.Spacing.tight) {
                Text(reaction.key)
                    .font(.caption)

                // One person is what a lone emoji already says. The number appears when
                // there is something to count.
                if reaction.count > 1 {
                    Text(reaction.count, format: .number)
                        .font(.caption2.weight(.medium).monospacedDigit())
                        .foregroundStyle(reaction.isMine ? AnyShapeStyle(.accentInk) : AnyShapeStyle(.secondary))
                }
            }
            .padding(.horizontal, Theme.Spacing.close)
            .padding(.vertical, Theme.Spacing.tight)
            // Two fills, and the opaque one underneath is load-bearing. The pill overlaps the
            // bubble, and the grey above is translucent — laid straight over a blue bubble it
            // would take its colour and turn to mud. The page's own background goes down
            // first, so the pill sits *on* the bubble rather than bleeding through it.
            .background {
                Capsule()
                    .fill(.background)
                    .overlay {
                        Capsule().fill(reaction.isMine ? Color.ownReaction : Color.incomingBubble)
                    }
            }
            .contentShape(.capsule)
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(Text(Strings.Message.Menu.reaction(reaction.key, reaction.count)))
        // What pressing it will do, which is the one thing the pill's appearance cannot
        // say out loud.
        .accessibilityHint(Text(reaction.isMine ? Strings.Message.Menu.removeReaction : Strings.Message.Menu.addReaction))
        .accessibilityAddTraits(reaction.isMine ? [.isButton, .isSelected] : .isButton)
    }
}

/// Sending, sent, read. Shown only on your own messages, and never as a raw word.
struct DeliveryTick: View {
    let status: DeliveryStatus
    /// Whether this is the message that says "read" for all of them — see `Message.carriesReadMark`.
    ///
    /// Every message above the watermark is read, and drawing an eye on each of them stacked the
    /// same fact down the side of the screen until it read as decoration. So the column says only
    /// what is still outstanding: a checkmark while a message is out and unread, the eye on the
    /// newest one that has been read, and nothing at all above it. An empty margin is the state
    /// people want to end up in, and it is the one that should be quietest.
    var carriesReadMark = false

    var body: some View {
        Group {
            if let symbol {
                // One image whose symbol changes, rather than a different image per state, so the
                // change can be *seen*: the clock turns into the tick, and the tick into the eye,
                // the way Telegram's status turns over in place when a message lands and when it is
                // read. A different view per state could only blink.
                Image(systemName: symbol)
                    .contentTransition(.symbolEffect(.replace))
                    .transition(.scale(scale: 0.5).combined(with: .opacity))
            }
        }
        .font(.caption2)
        // Grey on the app's page; on a wallpaper, ink chosen against it — see `onWallpaperInk`.
        .onWallpaperInk()
        // Scoped to the mark and to the symbol it shows, and to nothing else in the row: the rest of
        // a message that is merely changing still changes at once (see `MessageRow`).
        .animation(.smooth(duration: Theme.Timing.chrome), value: symbol)
        .accessibilityLabel(Text(label))
    }

    private var symbol: String? {
        switch status {
        case .sending:
            "clock"
        case .sent:
            "checkmark"
        case .read where !carriesReadMark:
            // Read, and the eye below it already said so. Nothing to add.
            nil
        case .read:
            // A glance, not a second tick: "sent" and "read" as one checkmark and two, or a
            // checkmark and a ringed checkmark, are the same small mark twice and the eye is
            // the difference read at a distance.
            "eye.fill"
        case .failed:
            // Never drawn: `MessageRow` sends failures to `SendFailureBadge`. Progress
            // is worth a whisper; a message that never left is not.
            nil
        }
    }

    private var label: LocalizedStringResource {
        switch status {
        case .sending: Strings.Message.Delivery.sending
        case .sent: Strings.Message.Delivery.sent
        case .read: Strings.Message.Delivery.read
        case .failed: Strings.Message.Delivery.failed
        }
    }
}

/// A message that did not go. Red, filled, and big enough to be believed.
///
/// It is a button because it used to look like one and do nothing: an exclamation mark you
/// can press and that answers nothing is worse than no mark at all, because it teaches the
/// user that the app knows something it will not tell them. Pressing it now says what is
/// wrong and what to do — and on the Mac hovering says it too, without a click.
struct SendFailureBadge: View {
    let failure: SendFailure

    /// Sends this one message again. Only ever offered where that can work — see
    /// `SendFailure.canRetry`.
    let onRetry: (() -> Void)?

    /// Sends it past a verification that no longer holds — see `SendFailure.canSendAnyway`.
    var onSendAnyway: () -> Void = {}

    /// Drop the failed send when the active conversation store supports it.
    let onDiscard: (() -> Void)?

    @State private var isShowingReason = false

    /// What the hit area needs on each side to reach Apple's 44pt floor around a 20pt badge.
    private var touchInset: CGFloat {
        (Theme.Size.minimumTapTarget - Theme.Size.failureBadge) / 2
    }

    var body: some View {
        Button {
            isShowingReason = true
        } label: {
            Image(systemName: "exclamationmark.circle.fill")
                .font(.system(size: Theme.Size.failureBadge))
                // Palette, so the disc is red and the mark punched out of it in white.
                // A red glyph on the app's own background would be a thin, apologetic
                // thing; a filled disc is what an unsent message deserves.
                .symbolRenderingMode(.palette)
                .foregroundStyle(.white, .red)
                // The badge is 20pt across and a finger is not. The padding grows the hit
                // area to the 44pt floor, and the negative padding then takes that space
                // back out of the *layout* — the touch target stays big while the badge
                // sits close to the bubble instead of holding a 44pt column open beside it.
                .padding(touchInset)
                .contentShape(.circle)
                .padding(-touchInset)
        }
        .buttonStyle(.plain)
        .popover(isPresented: $isShowingReason) {
            SendFailureReason(failure: failure, onRetry: onRetry.map { retry in
                {
                    isShowingReason = false
                    retry()
                }
            }, onSendAnyway: {
                isShowingReason = false
                onSendAnyway()
            }, onDiscard: onDiscard.map { discard in
                {
                    isShowingReason = false
                    discard()
                }
            })
            // Without this an iPhone turns the popover into a half-height sheet, which is
            // a whole ceremony for one sentence.
            .presentationCompactAdaptation(.popover)
        }
        // The Mac gets the same sentence on hover; VoiceOver takes it as a hint.
        .help(Text(failure.explanation))
        .accessibilityLabel(Text(Strings.Message.Delivery.failed))
        .accessibilityHint(Text(failure.explanation))
    }
}

/// What the badge says when pressed: what went wrong, a way to send the message again where
/// that would achieve something, and — always — a way to be rid of it.
///
/// Its own view, and not `internal` by accident: a popover cannot be rendered offscreen, so
/// this is the only way its layout can be looked at in a test rather than by tapping a
/// simulator and hoping.
struct SendFailureReason: View {
    let failure: SendFailure
    let onRetry: (() -> Void)?
    var onSendAnyway: () -> Void = {}
    let onDiscard: (() -> Void)?

    var body: some View {
        VStack(alignment: .leading, spacing: Theme.Spacing.close) {
            Text(Strings.Room.sendFailedTitle)
                .font(.headline)
            Text(failure.explanation)
                .font(.callout)
                .foregroundStyle(.secondary)

            // Stacked, not side by side. Two labelled buttons in Russian do not fit across
            // 280pt, and a popover that truncates the way out of a stuck message is worse
            // than one that is a row taller. Full width apiece, so each is also a tap target
            // the size of the sentence above it.
            VStack(spacing: Theme.Spacing.close) {
                // Sending again is offered only where it can achieve something. On a file
                // that is gone, or a type the server will never accept, the queue would pick
                // the message up, fail on the very same thing, and hand back the very same
                // red badge — a button that does that is worse than no button, because it
                // looks like the app is working on a problem it cannot touch.
                if failure.canRetry, let onRetry {
                    Button(action: onRetry) {
                        Label(Strings.Message.Delivery.sendAgain, systemImage: "arrow.clockwise")
                            .frame(maxWidth: .infinity)
                    }
                    .buttonStyle(.primaryAction)
                }

                // In place of "Send again" where sending again would stop on the same thing: a
                // person the user verified no longer checks out. The sentence above says what
                // pressing this means; the button only says what it does.
                if failure.canSendAnyway {
                    Button(action: onSendAnyway) {
                        Label(Strings.Message.Delivery.sendAnyway, systemImage: "paperplane")
                            .frame(maxWidth: .infinity)
                    }
                    .buttonStyle(.primaryAction)
                }

                // Where the store supports removal, the failed item can be cleared locally.
                if let onDiscard {
                    Button(role: .destructive, action: onDiscard) {
                        Label(Strings.Message.Delivery.discard, systemImage: "trash")
                            .frame(maxWidth: .infinity)
                    }
                    .buttonStyle(.bordered)
                    .tint(.red)
                    .destructiveTint()
                }
            }
            .padding(.top, Theme.Spacing.tight)
        }
        .padding(Theme.Spacing.roomy)
        // A *fixed* width, not a maximum. Given a maximum, the popover measures its height
        // against the widest the text could be — one long line — and then shows it wrapped
        // into three, clipping the top and bottom off its own content. Fix the width first
        // and the height it computes is the height the text really is.
        .frame(width: Theme.Size.failurePopover, alignment: .leading)
        .fixedSize(horizontal: false, vertical: true)
    }
}

/// Round video messages. A circle, masked, exactly as recorded — and played inside it.
///
/// It plays *in place* rather than opening anything: a circle is a glance, and a full-screen
/// player with a scrubber for four seconds of somebody's face is a ceremony nobody asked for.
/// Press it and it plays; press it again, or let it reach the end, and it is a still again.
struct VideoNoteView: View {
    @ScaledSize(Theme.Size.minimumTapTarget) private var playGlyph
    let attachment: Attachment

    /// How big it goes while it plays — the width of the conversation, worked out by the row
    /// around it. See `MessageRow.playingDiameter`.
    let playingDiameter: CGFloat

    @Environment(\.mediaLoader) private var loader

    @State private var playback = VideoPlayback()

    private var diameter: CGFloat {
        playback.isPlaying ? playingDiameter : Theme.Size.videoNote
    }

    var body: some View {
        Group {
            if let player = playback.player {
                VideoSurface(player: player)
            } else {
                MediaThumbnail(attachment: attachment, size: 400, obeysAutoDownload: true)
            }
        }
        // It grows while it plays and settles back when it ends. The frame is animated, not
        // a `scaleEffect`: scaling would leave the circle drawn over the messages around it
        // while the layout still believed it was 200pt wide. Growing the frame moves the
        // conversation out of its way — which is what makes the note look like it is coming
        // forward rather than sitting on top of everything.
        .frame(width: diameter, height: diameter)
        // The circle is a mask, not a background: the video underneath really is
        // square, so nothing is cropped away that the sender meant to show.
        .clipShape(.circle)
        .overlay {
            if playback.isLoading {
                ProgressView()
                    .tint(.white)
            } else if !playback.isPlaying {
                Image(systemName: "play.circle.fill")
                    .font(.system(size: playGlyph))
                    .foregroundStyle(.white.opacity(0.9))
                    .shadow(radius: 8)
                    // The play button gets out of the way rather than blinking out: it
                    // shrinks into the picture it was covering as that picture starts to
                    // move, and grows back out of it when the clip is over.
                    .transition(.scale(scale: 0.6).combined(with: .opacity))
            }
        }
        .overlay(alignment: .bottom) {
            // While it plays, the clock would be counting nothing: the length is what you
            // wanted to know *before* pressing it.
            if !playback.isPlaying, let duration = attachment.duration {
                Text(Duration.seconds(duration), format: .time(pattern: .minuteSecond))
                    .font(.caption2.monospacedDigit())
                    .foregroundStyle(.white)
                    .padding(.horizontal, Theme.Spacing.close)
                    .padding(.vertical, Theme.Spacing.withinRun)
                    .background(.black.opacity(Theme.Backdrop.plate), in: Capsule())
                    .padding(.bottom, Theme.Spacing.normal)
                    .transition(.opacity)
            }
        }
        // No `.animation(value:)` here. The spring lives on the change itself, in
        // `VideoPlayback` — a modifier watching `isPlaying` could not animate this, because
        // the picture inside the circle is replaced at the same moment the circle resizes,
        // and SwiftUI inserts a *different* view at its final size rather than growing the
        // old one. Animating the transaction covers the resize and the overlays with it.
        .overlay(alignment: .bottom) {
            if playback.failed {
                Text(Strings.Message.Media.loadFailed)
                    .font(.caption2)
                    .foregroundStyle(.white)
                    .padding(.horizontal, Theme.Spacing.close)
                    .padding(.vertical, Theme.Spacing.withinRun)
                    .background(.black.opacity(Theme.Backdrop.plate), in: Capsule())
                    .padding(.bottom, Theme.Spacing.normal)
            }
        }
        // One tap plays, and one tap stops — and it waits a quarter of a second first, in case
        // the finger is on its way to a second tap and the circle is being reacted to rather
        // than watched. Both gestures now reach a video note; `MessageTaps` is where the two
        // are told apart.
        .messageTap { toggle() }
        // …and the same thing said in the one language a tap gesture does not speak.
        //
        // A `.onTapGesture` is invisible to VoiceOver. Not hard to reach, not badly labelled —
        // *absent*: the accessibility tree has no button here, so there was no way to play a video
        // message at all. The gesture stays for the eye and the finger; this is the same act,
        // offered to everyone else.
        .accessibilityAddTraits(.isButton)
        .accessibilityAction { toggle() }
        .accessibilityLabel(Text(Strings.Message.Media.videoNote))
        .accessibilityHint(Text(playback.isPlaying ? Strings.Message.Media.pause
                                                   : Strings.Message.Media.play))
        // The bytes are plaintext on disk while this is on screen. Scroll the message away
        // and they go with it.
        .onDisappear { playback.stop() }
    }

    private func toggle() {
        if playback.isPlaying {
            playback.stop()
        } else {
            Task { await playback.play(attachment, using: loader, stopsAtEnd: true) }
        }
    }
}

/// A music file, or any sound that is not a voice message: played in the bubble, the way a voice
/// message is, and not opened as a document somewhere else.
///
/// A round play button, the track's name, and a bar that fills as it plays — draggable, because a
/// song, unlike a voice message, is a thing people skip about in. The time under it counts up
/// while playing and shows the whole length otherwise.
struct AudioFileView: View {
    let attachment: Attachment

    @Environment(\.mediaLoader) private var loader
    @Environment(\.accent) private var accent

    @State private var playback = AudioPlayback()

    /// Where the finger is on the bar while it drags, so the bar follows it rather than the
    /// player, which only catches up when the finger comes up.
    @State private var scrubbing: Double?

    private var title: String {
        let name = (attachment.filename as NSString).deletingPathExtension
        return name.isEmpty ? attachment.filename : name
    }

    private var length: TimeInterval? { attachment.duration ?? playback.duration }

    var body: some View {
        HStack(spacing: Theme.Spacing.normal) {
            Button {
                Task { await playback.toggle(attachment, using: loader) }
            } label: {
                Group {
                    if playback.isLoading {
                        ProgressView()
                            .controlSize(.small)
                    } else {
                        Image(systemName: playback.isPlaying ? "pause.fill" : "play.fill")
                            .font(.body.weight(.semibold))
                            .contentTransition(.symbolEffect(.replace))
                    }
                }
                .frame(width: Theme.Size.minimumTapTarget, height: Theme.Size.minimumTapTarget)
                .background(Circle().fill(.primary.opacity(0.12)))
                .contentShape(.circle)
            }
            .buttonStyle(.plain)
            .accessibilityLabel(Text(playback.isPlaying ? Strings.Message.Media.pause
                                                        : Strings.Message.Media.play))

            VStack(alignment: .leading, spacing: Theme.Spacing.tight) {
                Text(title)
                    .font(.subheadline.weight(.medium))
                    .lineLimit(1)
                    .truncationMode(.middle)

                bar

                time
                    .font(.caption.monospacedDigit())
                    .opacity(0.7)
            }
            .frame(minWidth: Theme.Size.audioTrack, alignment: .leading)
        }
        .onDisappear { playback.stop() }
    }

    private var shown: Double { scrubbing ?? playback.progress }

    private var bar: some View {
        GeometryReader { proxy in
            ZStack(alignment: .leading) {
                Capsule().opacity(0.25)
                Capsule().frame(width: proxy.size.width * shown)
            }
            .frame(height: Theme.Size.waveformBar * 2)
            .frame(maxHeight: .infinity)
            .contentShape(.rect)
            .gesture(
                DragGesture(minimumDistance: 0)
                    .onChanged { value in
                        guard playback.duration != nil else { return }
                        scrubbing = min(max(value.location.x / max(proxy.size.width, 1), 0), 1)
                    }
                    .onEnded { _ in
                        if let scrubbing { playback.seek(to: scrubbing) }
                        scrubbing = nil
                    }
            )
        }
        .frame(height: Theme.Size.audioScrubber)
        .animation(.linear(duration: 0.05), value: playback.progress)
        .accessibilityHidden(true)
    }

    @ViewBuilder
    private var time: some View {
        if let length {
            if playback.isPlaying || shown > 0 {
                // Two clock readings and a slash — numbers, not words, so nothing to translate.
                let pattern = Duration.TimeFormatStyle(pattern: .minuteSecond)
                Text(verbatim: Duration.seconds(length * shown).formatted(pattern)
                     + " / " + Duration.seconds(length).formatted(pattern))
            } else {
                Text(Duration.seconds(length), format: .time(pattern: .minuteSecond))
            }
        }
    }
}

/// A voice message: a play button, the shape of the sound, and how far through it is.
///
/// The waveform is the sender's own — computed on their device and sent with the message — so
/// both sides look at the same picture rather than each guessing at one from bytes they have
/// not downloaded. It doubles as the progress bar: the bars ahead of the playhead are faint and
/// the ones behind it are solid, which is a scrubber that takes no extra room and needs no
/// label. There is deliberately no draggable handle: this is a message, not a track, and the
/// thing people do with a voice message is listen to it from the start.
struct VoiceMessageView: View {
    let attachment: Attachment
    let waveform: [Float]

    /// What it is dressed in, which decides its one colour: the accent on a grey bubble and on none,
    /// the bubble's own ink on one that is the accent already.
    var style: BubbleStyle = .incoming

    /// The message whose time goes in the bubble's corner, under the button for its words. Nil in
    /// the compact column, where the time has a place of its own at the end of the line.
    var marks: Message?

    @Environment(\.mediaLoader) private var loader
    @Environment(\.accent) private var accent
    @Environment(\.colorScheme) private var colorScheme

    @State private var playback = AudioPlayback()

    private var ink: Color {
        style == .own ? accent.onBubbleColor : accent.textColor(in: colorScheme)
    }

    /// The words, once asked for — see `VoiceTranscriber`, which keeps them in memory only.
    @State private var transcript: Transcript = .hidden

    private enum Transcript: Equatable {
        case hidden
        case working
        case shown(String)
        case failed(VoiceTranscriber.Failure)
    }

    /// Thirty bars, whatever the sender sent: a voice message is a bubble in a conversation, and a
    /// hundred-and-twenty two-point bars in one is a barcode. Each is the loudest of the stretch it
    /// stands for, so the end of a long message is drawn too and not just its first thirty samples.
    private var bars: [Float] {
        let count = 30
        guard waveform.count > count else { return waveform }
        return (0..<count).map { bar in
            waveform[bar * waveform.count / count..<(bar + 1) * waveform.count / count].max() ?? 0
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: Theme.Spacing.close) {
            player
            transcriptText
        }
        .animation(.smooth(duration: Theme.Timing.chrome), value: transcript)
        // The bytes are plaintext on disk while this is playing. Scroll it away and they go.
        .onDisappear { playback.stop() }
    }

    @ViewBuilder
    private var transcriptText: some View {
        switch transcript {
        case .hidden, .working:
            EmptyView()
        case let .shown(text):
            Text(verbatim: text)
                .font(.body)
                .textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)
        case let .failed(failure):
            Text(Self.explanation(of: failure))
                .font(.footnote)
                .opacity(0.7)
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    private static func explanation(of failure: VoiceTranscriber.Failure) -> LocalizedStringResource {
        switch failure {
        case .notAllowed: Strings.Message.Transcript.notAllowed
        case .unavailable: Strings.Message.Transcript.unavailable
        case .nothingHeard: Strings.Message.Transcript.nothingHeard
        case .failed: Strings.Message.Transcript.failed
        }
    }

    /// Words, or not: pressed once it transcribes (or shows what it already did), pressed again it
    /// folds them away.
    private var transcribeButton: some View {
        Button {
            switch transcript {
            case .shown, .failed:
                transcript = .hidden
            case .working:
                break
            case .hidden:
                if let known = VoiceTranscriber.shared.cached(attachment) {
                    transcript = .shown(known)
                    return
                }
                guard let loader else { return }
                transcript = .working
                Task {
                    do {
                        transcript = .shown(try await VoiceTranscriber.shared.transcribe(attachment, using: loader))
                    } catch {
                        transcript = .failed(error as? VoiceTranscriber.Failure ?? .failed)
                    }
                }
            }
        } label: {
            Group {
                if transcript == .working {
                    ProgressView().controlSize(.mini)
                } else {
                    Image(systemName: isShowingWords ? "text.bubble.fill" : "text.bubble")
                        .font(.body.weight(.medium))
                }
            }
            .foregroundStyle(ink)
            .frame(width: Theme.Size.voiceWordsWidth, height: Theme.Size.voiceWordsHeight)
            .background(ink.opacity(Theme.Backdrop.wash),
                        in: RoundedRectangle(cornerRadius: Theme.Spacing.normal, style: .continuous))
            .contentShape(.rect)
        }
        .buttonStyle(.plain)
        .accessibilityLabel(Text(isShowingWords ? Strings.Message.Transcript.hide : Strings.Message.Transcript.show))
    }

    private var isShowingWords: Bool {
        if case .shown = transcript { return true }
        return false
    }

    private var playButton: some View {
        Button {
            Task { await playback.toggle(attachment, using: loader) }
        } label: {
            ZStack {
                Circle().fill(style == .own ? accent.onBubbleColor : accent.color)

                // On the bubble's own colour when the circle is its ink, so the two change places.
                Group {
                    if playback.isLoading {
                        ProgressView()
                            .controlSize(.small)
                    } else {
                        Image(systemName: playback.isPlaying ? "pause.fill" : "play.fill")
                            .font(.title3)
                            // The glyph swaps under the thumb that pressed it, so it swaps in
                            // place rather than blinking.
                            .contentTransition(.symbolEffect(.replace))
                    }
                }
                .foregroundStyle(style == .own ? AnyShapeStyle(accent.color) : accent.foreground(in: colorScheme))
            }
            .frame(width: Theme.Size.voicePlay, height: Theme.Size.voicePlay)
            .contentShape(.circle)
        }
        .buttonStyle(.plain)
        .accessibilityLabel(Text(playback.isPlaying ? Strings.Message.Media.pause
                                                    : Strings.Message.Media.play))
    }

    private var player: some View {
        HStack(alignment: .center, spacing: Theme.Spacing.close) {
            playButton

            VStack(alignment: .leading, spacing: Theme.Spacing.tight) {
                HStack(spacing: 2) {
                    ForEach(Array(bars.enumerated()), id: \.offset) { index, sample in
                        Capsule()
                            .fill(ink)
                            .frame(width: Theme.Size.waveformBar,
                                   height: max(Theme.Size.waveformBarMinimum, CGFloat(sample) * Theme.Size.waveform))
                            // Played or not: faint ahead of the playhead, solid behind it.
                            .opacity(hasPlayed(index) ? 1 : 0.35)
                    }
                }
                .frame(height: Theme.Size.waveform)
                .animation(.linear(duration: 0.05), value: playback.progress)

                if let duration = attachment.duration {
                    Text(Duration.seconds(duration), format: .time(pattern: .minuteSecond))
                        .font(.caption.monospacedDigit())
                        .foregroundStyle(ink)
                }
            }

            VStack(alignment: .trailing, spacing: Theme.Spacing.tight) {
                transcribeButton

                if let marks {
                    // In the bubble's ink and not the one for standing on a wallpaper.
                    MessageMarks(message: marks)
                        .environment(\.hasWallpaper, false)
                }
            }
        }
    }

    private func hasPlayed(_ index: Int) -> Bool {
        guard !bars.isEmpty else { return false }
        return Double(index) / Double(bars.count) < playback.progress
    }
}

/// A sticker: the picture its sender drew, at the size it was drawn, on nothing at all.
///
/// The *file*, not a thumbnail, and that is the one decision in here worth defending. Three
/// reasons, any one of which would be enough. A sticker is small by construction — the pack
/// formats cap them around 512 points and a few tens of kilobytes — so a thumbnail saves
/// nothing worth having. `getMediaThumbnail` asks the *server* to do the resizing, and a
/// sticker sent as an encrypted file is ciphertext to the server: it is the same wall video
/// notes hit, and the answer would be a grey box. And a server that does resize it is free to
/// hand back a JPEG, which cannot carry transparency — the sticker would arrive matted onto a
/// black rectangle, which is precisely the thing a sticker must not be.
///
/// An animated sticker shows its first frame: `UIImage(data:)` does not animate APNG or WebP,
/// and teaching it to is a job of its own. A still sticker is still a sticker; an empty square
/// is not.
struct StickerView: View {
    let attachment: Attachment

    /// The longest edge. The timeline's size unless the sticker sheet or its tabs ask for less.
    var side: CGFloat = Theme.Size.sticker

    @Environment(\.mediaLoader) private var loader

    @State private var image: Image?
    @State private var failed = false

    /// The sticker's own shape, fitted into `Theme.Size.sticker` on its longest edge — worked
    /// out from the event rather than from the bytes, so the row is the right size before the
    /// picture lands and the conversation does not jump when it does. A sticker whose sender
    /// sent no dimensions is assumed square, which is what almost all of them are.
    static func size(of attachment: Attachment, side: CGFloat = Theme.Size.sticker) -> CGSize {
        let ratio = CGFloat(attachment.aspectRatio ?? 1)
        guard ratio > 0 else { return CGSize(width: side, height: side) }

        return ratio >= 1
            ? CGSize(width: side, height: side / ratio)
            : CGSize(width: side * ratio, height: side)
    }

    var body: some View {
        Group {
            if let image {
                image
                    .resizable()
                    .scaledToFit()
            } else if failed {
                // No bubble to put a marker in, so the marker is the whole message. Quiet, and
                // the same glyph a picture that would not load gets.
                Image(systemName: "photo.badge.exclamationmark")
                    .font(.title2)
                    .foregroundStyle(.secondary)
            } else {
                ProgressView()
            }
        }
        .frame(width: Self.size(of: attachment, side: side).width,
               height: Self.size(of: attachment, side: side).height)
        .task(id: attachment.mediaID) {
            guard image == nil, let loader else { return }
            do {
                image = Image(mediaData: try await loader.data(for: attachment))
                failed = (image == nil)
            } catch {
                failed = true
            }
        }
    }
}

/// A photo or a video still, sized to the shape the sender recorded.
///
/// The aspect ratio comes from the event, not from the downloaded bytes, so the bubble
/// is the right shape *before* the picture arrives and the timeline does not jump
/// around as things load.
struct PictureBubble: View {
    @ScaledSize(Theme.Size.avatar) private var playGlyph
    /// The conversation's height with the keyboard down — see `EnvironmentValues.timelineHeight`.
    @Environment(\.timelineHeight) private var timelineHeight

    let attachment: Attachment

    /// Which message this is, so that the viewer it opens can find this picture among the room's
    /// other ones and be swiped through from here — see `RoomMediaSource`.
    let messageID: String

    /// The edge drawn around the picture — the bubble it stands in for, or nothing at all.
    let style: BubbleStyle

    let isPlayable: Bool

    /// Who sent it and when — carried through the bubble to the viewer, which puts them at the
    /// top of the screen. A photo opened full-screen has none of what the timeline was saying
    /// around it: no side of the conversation, no name above it, no clock beside it. See
    /// `MediaPager`.
    let sender: String
    let timestamp: Date

    /// The caption, painted by `MessageContent` with its links and mentions live. Nil draws the
    /// attachment's plain caption, for the places that have no painter to hand.
    var caption: AnyView?

    /// The photograph, once it has arrived, kept so the bubble can be made out of it. See
    /// `backdrop`.
    @State private var loaded: Image?

    /// The picture, opened — and with it every other picture in the room, so that the viewer can
    /// be swiped through from the one that was tapped. A photo and an ordinary video both come
    /// here; a circle does not, because a circle is a glance and plays where it stands.
    ///
    /// Photos used to have no tap at all: the bubble was a picture you could look at and not
    /// touch, which on a phone reads as a broken app rather than as a decision.
    @State private var opened: OpenedMedia?

    /// The room's pictures, asked for at the moment one is opened — see `RoomMediaSource`.
    @Environment(\.roomMedia) private var roomMedia

    /// Tells the room the viewer is over it — see `EnvironmentValues.coversRoom`.
    @Environment(\.coversRoom) private var coversRoom

    /// What the viewer was opened on: the whole run of the room's media, and which of them the
    /// finger landed on.
    private struct OpenedMedia: Identifiable {
        let items: [MediaItem]
        let index: Int
        var id: String { items[index].id }
    }

    private var aspectRatio: CGFloat {
        CGFloat(attachment.aspectRatio ?? 4 / 3)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            picture

            if let plain = attachment.caption {
                Group {
                    if let caption { caption } else { Text(plain) }
                }
                    .font(.body)
                    // White, because what is behind it is a darkened photograph and not the
                    // bubble fill the rest of the app writes on. `.primary` here would be
                    // black text on somebody's night sky in the light appearance, and it
                    // would be unreadable exactly half the time — which is worse than always.
                    .foregroundStyle(.white)
                    .padding(.horizontal, Theme.Spacing.captionHorizontal)
                    .padding(.vertical, Theme.Spacing.captionVertical)
            }
        }
        .padding(Theme.Spacing.tight)
        .background { backdrop }
        .clipShape(BubbleShape())
        .pictureBorder(style)
        // The bubble, and not the rectangle around it: this is the shape a long press lifts
        // off the conversation, and it now takes in the blurred frame and the caption as well
        // as the photograph — which is the point of their being one bubble at all.
        .contentShape(BubbleShape())
        // A cover over the whole app on the phone, and a full-screen space of its own on the Mac:
        // a photograph in a sheet is a photograph with the room showing above it and a card's
        // corners cut out of it, which is not what looking at a picture is anywhere else.
        .mediaViewer(item: $opened) { opened in
            MediaPager(items: opened.items, startIndex: opened.index)
        }
        #if os(iOS)
        // A cover makes the room underneath "disappear" as far as SwiftUI is concerned, and the
        // room used to take that for the reader leaving: the draft saved, the timeline stopped,
        // and — worse — a latch left set so that the *real* way out later did none of it.
        .onChange(of: opened != nil) { _, isOpen in coversRoom(isOpen) }
        #endif
    }

    /// Opens the viewer on this picture, with the room's other pictures either side of it.
    ///
    /// The room may not be offering a list — a search result, a pinned message, anywhere a bubble is
    /// drawn outside a conversation — and a picture that could not be found in the list it was
    /// handed is treated the same way: this photograph, alone, which is exactly what opening one
    /// used to do everywhere.
    private func open() {
        let items = roomMedia?.viewable() ?? []

        if let index = items.firstIndex(where: { $0.id == messageID }) {
            opened = OpenedMedia(items: items, index: index)
            return
        }

        let alone = MediaItem(id: messageID,
                              attachment: attachment,
                              kind: isPlayable ? .video : .photo,
                              sender: sender,
                              timestamp: timestamp)
        opened = OpenedMedia(items: [alone], index: 0)
    }

    /// The picture itself, sharp, sitting on the blur of itself. It keeps the image it fetched,
    /// which is the one `backdrop` blurs — see there.
    private var picture: some View {
        MediaThumbnail(attachment: attachment, onLoad: { loaded = $0 }, obeysAutoDownload: true)
            .aspectRatio(aspectRatio, contentMode: .fit)
            .frame(maxWidth: Theme.Size.picture)
                // Half the *timeline's* height, not half the screen's: on a Mac the window
                // is what the picture has to share with the conversation, and on iPhone the
                // two are the same thing anyway.
                //
                // The height is computed rather than clamped, and it has to be: a bare
                // `maxHeight` would leave a wide photo — already shorter than the limit —
                // sitting in a tall frame with empty space above and below it. Taking the
                // smaller of the two means the frame is only ever exactly as tall as the
                // picture in it.
                .containerRelativeFrame(.vertical) { height, _ in
                    min(Theme.Size.picture / aspectRatio,
                        (timelineHeight > 0 ? timelineHeight : height) * Theme.Size.pictureHeightFraction,
                        Theme.Size.pictureMaxHeight)
                }
                .overlay {
                    if isPlayable {
                        Image(systemName: "play.circle.fill")
                            .font(.system(size: playGlyph))
                            .foregroundStyle(.white.opacity(0.9))
                            .shadow(radius: 8)
                    }
                }
                .overlay(alignment: .bottomTrailing) {
                    if isPlayable, let duration = attachment.duration {
                        Text(Duration.seconds(duration), format: .time(pattern: .minuteSecond))
                            .font(.caption2.monospacedDigit())
                            .foregroundStyle(.white)
                            .padding(.horizontal, Theme.Spacing.close)
                            .padding(.vertical, Theme.Spacing.withinRun)
                            .background(.black.opacity(Theme.Backdrop.plate), in: Capsule())
                            .padding(Theme.Spacing.close)
                    }
                }
                .clipShape(RoundedRectangle(cornerRadius: Theme.Radius.picture, style: .continuous))
                .contentShape(.rect)
                // …unless a second tap is on its way, in which case the pair is the quick
                // reaction and the photograph stays where it is. See `MessageTaps`.
                .messageTap { open() }
                // The same act, in the language a tap gesture does not speak — see `VideoNoteView`.
                // Without this there is no way to open a photograph with VoiceOver on: the gesture
                // simply does not exist in the accessibility tree.
                .accessibilityAddTraits(.isButton)
                .accessibilityAction { open() }
                .accessibilityLabel(Text(isPlayable ? Strings.Message.Media.video
                                                    : Strings.Message.Media.photo))
                .accessibilityHint(Text(Strings.Message.Media.openFullScreen))
    }

    /// The bubble's fill: this same photograph, blurred past reading and taken down dark.
    ///
    /// *This* photograph, and not another copy of it. It used to ask the loader for its own
    /// 64pt thumbnail, on the reasoning that a blur needs nothing bigger and the SDK is holding
    /// the bytes anyway — but the SDK's cache is keyed by size, so a second size is a second
    /// request and a second decode, and every picture in the timeline paid for two. The sharp
    /// copy above hands its image over the moment it lands (`MediaThumbnail.onLoad`), and this
    /// blurs what is already there. One fetch.
    ///
    /// Nothing at all until then: an empty bubble for the half-second before the picture
    /// arrives is what the rest of the timeline looks like anyway, and a second spinner behind
    /// the first one was never worth a round trip.
    @ViewBuilder
    private var backdrop: some View {
        if let loaded {
            loaded
                .resizable()
                .scaledToFill()
                .blur(radius: Theme.Backdrop.blur)
                // Drawn larger than the bubble and clipped back to it, so the blur's own soft
                // edges fall outside the frame — see `Theme.Backdrop.overdraw`.
                .scaleEffect(Theme.Backdrop.overdraw)
                .overlay(Color.black.opacity(Theme.Backdrop.dim))
                // It is scenery. Every press in this bubble belongs to the picture on top of it.
                .allowsHitTesting(false)
        }
    }
}

extension AnyTransition {
    /// The row of emoji under a message coming and going: it grows from the edge of the bubble
    /// and fades, while the row's height eases open or shut behind it — see `MessageRow.body`.
    static var reactionsAppear: AnyTransition {
        .scale(scale: 0.6, anchor: .top).combined(with: .opacity)
    }
}

/// Animates a view's height when `trigger` changes, and only then — so a reaction coming or going
/// opens or closes the row smoothly and pushes its neighbours along with it, while a photo landing
/// or an edit changes the height at once, as before.
///
/// The natural height is measured inside, unconstrained, and the frame is set outside it, so the
/// measurement never depends on the frame it sets.
private struct AnimatesHeight<Trigger: Equatable>: ViewModifier {
    let trigger: Trigger

    @State private var height: CGFloat?
    @State private var measuredFor: Trigger?

    func body(content: Content) -> some View {
        content
            .fixedSize(horizontal: false, vertical: true)
            .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { natural in
                if let measuredFor, measuredFor != trigger, height != nil {
                    withAnimation(.smooth(duration: Theme.Timing.reaction)) { height = natural }
                } else {
                    height = natural
                }
                measuredFor = trigger
            }
            .frame(height: height, alignment: .top)
    }
}

extension View {
    /// See `AnimatesHeight`.
    func animatesHeight<Trigger: Equatable>(when trigger: Trigger) -> some View {
        modifier(AnimatesHeight(trigger: trigger))
    }
}
