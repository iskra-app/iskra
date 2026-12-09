import SwiftUI
import IskraCore
import IskraDesign

/// The folders, as tabs over the chat list — "All" first, then each folder with how many of its
/// chats have something unread. Telegram's strip, on glass, because it floats over the list like
/// the rest of the navigation layer.
///
/// Nothing at all when the account has no folders: a strip with one tab in it is a control that
/// does nothing.
struct FolderTabs: View {
    let folders: [ChatFolder]
    let rooms: [RoomSummary]
    let archived: [RoomSummary]
    @Binding var selection: String
    let onEdit: () -> Void

    var body: some View {
        let allChats = FolderTabStrip.Tab(id: "", title: String(app: Strings.Folders.all),
                                         unread: rooms.filter(\.hasUnread).count)
        let tabs = folders.map { folder in
            FolderTabStrip.Tab(id: folder.id, title: folder.name,
                               unread: folder.rooms(from: rooms, archived: archived).filter(\.hasUnread).count)
        }
        FolderTabStrip(tabs: [allChats] + tabs, selection: $selection,
                       title: Text(Strings.Folders.title), onEdit: onEdit)
    }
}
