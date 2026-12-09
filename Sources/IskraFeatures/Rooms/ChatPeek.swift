import SwiftUI
import IskraCore
import IskraDesign

// MARK: - The row

extension View {
    /// Makes a chat row peekable: held on iPhone and iPad, right-clicked on a Mac. `onOpen` is
    /// what "Open chat" does — the same thing a tap on the row does.
    func chatPeek(_ room: RoomSummary, session: UserSession, onOpen: @escaping () -> Void) -> some View {
        modifier(ChatPeekTrigger(room: room, session: session, onOpen: onOpen))
    }
}

private struct ChatPeekTrigger: ViewModifier {
    let room: RoomSummary
    let session: UserSession
    let onOpen: () -> Void

    @Environment(\.chatPeek) private var peek

    /// Which folders this chat is in, opened from its menu — see `FolderMembershipSheet`.
    @State private var isChoosingFolders = false

    func body(content: Content) -> some View {
        content
            .pageSheet(isPresented: $isChoosingFolders) {
                FolderMembershipSheet(room: room, folders: session.folders)
            }
            // UIKit's hold on the phone, for the reason the message bubble uses it: a SwiftUI long
            // press inside a scrolling list takes the touch, and the list stops scrolling. See
            // `MessageHold`, which has the measurements.
            #if os(iOS)
            .overlay {
                MessageHold(duration: Theme.Timing.peekLift,
                            onPressingChanged: { _ in },
                            onHold: lift,
                            cancelsTouches: true)
            }
            #else
            // A Mac has no long press worth the name, and a right-click is where a Mac user looks
            // for everything a row can do.
            .contextMenu {
                Button(action: lift) {
                    Label(String(app: Strings.RoomList.Peek.peek), systemImage: "eye")
                }
            }
            #endif
            // And for VoiceOver, where a hold is not a gesture anybody can find.
            .accessibilityAction(named: Text(Strings.RoomList.Peek.peek), lift)
    }

    private func lift() {
        guard let peek, let timeline = session.peekTimeline(forRoomID: room.id) else { return }
        peek.present(ChatPeekPresentation(id: room.id, name: room.name, hasUnread: room.hasUnread,
                                          avatar: AnyView(RoomAvatar(name: room.name, url: room.avatarURL,
                                                                     size: Theme.Size.avatarToolbar, seed: room.avatarSeed,
                                                                     faces: room.faces)),
                                          conversation: AnyView(ChatPeekTimeline(timeline: timeline)),
                                          actions: actions, onOpen: onOpen))
    }

    /// The row's own swipe actions, as words — see `RoomListSwipeActions` — with "Open chat" in
    /// front and leaving left out: leaving asks first, and a confirmation raised from under a card
    /// that has just been put away is a question with nothing left on screen to ask it about.
    private var actions: [MessageMenuAction] {
        let roomList = session.roomList
        let roomID = room.id

        var actions = [
            MessageMenuAction(title: Strings.RoomList.Peek.open,
                              systemImage: "arrow.up.forward.app",
                              perform: onOpen),
            room.hasUnread
                ? MessageMenuAction(title: Strings.RoomList.Peek.markRead,
                                    systemImage: "envelope.open",
                                    perform: { Task { await roomList.markRead(roomID: roomID) } })
                : MessageMenuAction(title: Strings.RoomList.Peek.markUnread,
                                    systemImage: "envelope.badge",
                                    perform: { Task { await roomList.markUnread(roomID: roomID) } }),
            MessageMenuAction(title: room.isPinned ? Strings.RoomList.Swipe.unpin : Strings.RoomList.Swipe.pin,
                              systemImage: room.isPinned ? "pin.slash" : "pin",
                              perform: { [isPinned = room.isPinned] in
                                  Task { await roomList.setPinned(roomID: roomID, !isPinned) }
                              }),
            MessageMenuAction(title: room.isArchived ? Strings.RoomList.Swipe.unarchive : Strings.RoomList.Swipe.archive,
                              systemImage: room.isArchived ? "tray.and.arrow.up" : "archivebox",
                              perform: { [isArchived = room.isArchived] in
                                  Task { await roomList.setArchived(roomID: roomID, !isArchived) }
                              }),
        ]
        if !session.folders.folders.isEmpty, !room.isInvitation {
            actions.append(MessageMenuAction(title: Strings.Folders.addToFolder,
                                             systemImage: "folder.badge.plus",
                                             perform: { isChoosingFolders = true }))
        }
        return actions
    }
}

/// The Matrix timeline feeding the shared read-only chat preview.
private struct ChatPeekTimeline: View {
    let timeline: TimelineStore
    @AppStorage(MessageLayout.storageKey) private var messageLayout: MessageLayout = .default
    @State private var timelineWidth: CGFloat = 0

    var body: some View {
        conversation
            .task { try? await timeline.start() }
            .onDisappear { timeline.stop() }
    }

    private var conversation: some View {
        ScrollView {
            // Upside down, as the room itself is — see `RoomView.body`. The newest message is the
            // start of the content and history is added at its end, so a page landing above what
            // is being read moves nothing on the screen, and the card opens at the latest message
            // without having to be anchored there.
            LazyVStack(spacing: 0) {
                ForEach(placedRows.reversed()) { placed in
                    view(for: placed)
                        .flippedForTimeline()
                        .id(placed.id)
                }
            }
            .padding(.horizontal, Theme.Spacing.normal)
            // The top of the content, upside down, is the bottom of the card.
            .padding(.top, Theme.Spacing.close)
        }
        .scrollIndicators(.hidden)
        .flippedForTimeline()
        // Older messages when the reader nears the oldest end — which is what makes this a look at
        // the conversation and not at its last screenful. Turned over, that end is the bottom of
        // the content, and a card shorter than its history asks at once, which is what fills it.
        // `loadMore` ignores a call while a page is already coming and once the room has none left,
        // so asking on every change is free.
        .onScrollGeometryChange(for: CGFloat.self) { geometry in
            geometry.contentSize.height - geometry.contentOffset.y - geometry.containerSize.height
        } action: { _, toOldest in
            guard timeline.hasLoaded, toOldest < Self.historyMargin else { return }
            Task { await timeline.loadMore() }
        }
        .onGeometryChange(for: CGFloat.self) { proxy in
            proxy.size.width - Theme.Spacing.normal * 2
        } action: { width in
            timelineWidth = width
        }
        .environment(\.timelineWidth, timelineWidth)
        .overlay { placeholder }
    }

    /// How near the top, in points, before the next page is asked for. A screen's worth, so the
    /// page has usually landed before the reader gets there.
    private static let historyMargin: CGFloat = 600

    @ViewBuilder
    private var placeholder: some View {
        if timeline.didFailToLoad {
            ContentUnavailableView(String(app: Strings.Room.loadFailedTitle),
                                   systemImage: "exclamationmark.bubble",
                                   description: Text(Strings.Room.loadFailedMessage))
        } else if !timeline.hasLoaded {
            ProgressView()
        } else if timeline.rows.isEmpty {
            ContentUnavailableView(String(app: Strings.Room.emptyTitle),
                                   systemImage: "bubble.left.and.bubble.right")
        }
    }

    // MARK: - Rows

    /// A row and what it needs to know about the one above it — see `RoomView.PlacedRow`, which
    /// this is the read-only twin of.
    private struct PlacedRow: Identifiable {
        let row: TimelineRow
        let followsEvent: Bool
        let opensDay: Bool
        let id: String
    }

    private var placedRows: [PlacedRow] {
        var previousWasEvent = false
        var previousWasDivider = false
        return timeline.rows.map { row in
            let placed = PlacedRow(row: row,
                                   followsEvent: previousWasEvent,
                                   opensDay: previousWasDivider,
                                   id: timeline.viewIdentity(of: row))
            if case .event = row { previousWasEvent = true } else { previousWasEvent = false }
            previousWasDivider = row.isDivider
            return placed
        }
    }

    /// Nothing arrives animated. A message landing while somebody peeks is still news, but the
    /// arrival is timed against a conversation the room screen has settled, and this one has not.
    @ViewBuilder
    private func view(for placed: PlacedRow) -> some View {
        switch placed.row {
        case let .dayDivider(divider):
            DayDividerView(date: divider.date)
        case .unreadDivider:
            UnreadDividerView()
        case let .event(event):
            RoomEventRow(event: event, followsEvent: placed.followsEvent, opensDay: placed.opensDay)
        case let .message(message):
            switch messageLayout {
            case .bubbles:
                MessageRow(message: message,
                           isOneToOne: timeline.isOneToOne,
                           opensDay: placed.opensDay,
                           arrivesAnimated: false)
            case .compact:
                CompactMessageRow(message: message,
                                  opensDay: placed.opensDay,
                                  arrivesAnimated: false)
            }
        }
    }
}
