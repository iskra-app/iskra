import SwiftUI
#if !ISKRA_X_STANDALONE
import IskraCore
#endif
import IskraDesign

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
