#if DEBUG
import IskraCore
import SwiftUI

struct IskraXNativeRoomActions: ViewModifier {
    typealias Client = IskraXNativeConversationClient

    let room: RoomSummary
    let enabled: Bool
    let lastMessageID: String?
    let apply: (Client.PreferenceChange) -> Void

    func body(content: Content) -> some View {
        if enabled {
            content
                .swipeActions(edge: .leading) {
                    unread.tint(.blue)
                    pin.tint(.orange)
                }
                .swipeActions(edge: .trailing) { archive.tint(.indigo) }
                #if os(macOS)
                .contextMenu { unread; pin; archive }
                #endif
        } else {
            content
        }
    }

    private var unread: some View {
        Button {
            if room.hasUnread, let lastMessageID {
                apply(.markRead(id: lastMessageID))
            } else {
                apply(.markUnread(!room.hasUnread))
            }
        } label: {
            Label(String(app: room.hasUnread ? Strings.RoomList.Swipe.markRead : Strings.RoomList.Swipe.markUnread),
                  systemImage: room.hasUnread ? "envelope.open" : "envelope.badge")
        }
    }

    private var pin: some View {
        Button { apply(.pin(!room.isPinned)) } label: {
            Label(String(app: room.isPinned ? Strings.RoomList.Swipe.unpin : Strings.RoomList.Swipe.pin),
                  systemImage: room.isPinned ? "pin.slash" : "pin")
        }
    }

    private var archive: some View {
        Button { apply(.archive(!room.isArchived)) } label: {
            Label(String(app: room.isArchived ? Strings.RoomList.Swipe.unarchive : Strings.RoomList.Swipe.archive),
                  systemImage: room.isArchived ? "tray.and.arrow.up" : "archivebox")
        }
    }

    static func canRebase(_ change: Client.PreferenceChange, from before: Client.RoomPreferences,
                          onto latest: Client.RoomPreferences) -> Bool {
        switch change {
        case .archive: before.archived == latest.archived
        case .pin: (before.pinOrder != nil) == (latest.pinOrder != nil)
        case .markUnread: before.markedUnread == latest.markedUnread
        case .markRead: before.markedUnread == latest.markedUnread && before.lastRead == latest.lastRead
        case .draft: false
        }
    }
}
#endif
