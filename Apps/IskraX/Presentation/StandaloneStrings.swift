#if ISKRA_X_STANDALONE
import Foundation
import SwiftUI

enum Strings {
    enum SignIn { static let createAccount = LocalizedStringResource("signIn.createAccount") }
    enum Connection { static let offline = LocalizedStringResource("connection.offline") }
    enum Settings { static let lockEnable = LocalizedStringResource("settings.lockEnable") }
    enum Recovery { static let close = LocalizedStringResource("recovery.close") }

    enum Folders {
        static let add = LocalizedStringResource("folders.add")
        static let cancel = LocalizedStringResource("folders.cancel")
        static let done = LocalizedStringResource("folders.done")
    }

    enum Problem {
        static let title = LocalizedStringResource("problem.title")
        static let ok = LocalizedStringResource("problem.ok")
    }

    enum Lock {
        static let title = LocalizedStringResource("lock.title")
        static let unlock = LocalizedStringResource("lock.unlock")
        static let reason = LocalizedStringResource("lock.reason")
    }

    enum QR {
        static let scan = LocalizedStringResource("qr.scan")
        static let noCamera = LocalizedStringResource("qr.noCamera")
    }

    enum PhotoEditor {
        static let edit = LocalizedStringResource("photoEditor.edit")
        static let cancel = LocalizedStringResource("photoEditor.cancel")
        static let done = LocalizedStringResource("photoEditor.done")
        static let undo = LocalizedStringResource("photoEditor.undo")
        static let draw = LocalizedStringResource("photoEditor.draw")
        static let text = LocalizedStringResource("photoEditor.text")
        static let crop = LocalizedStringResource("photoEditor.crop")
        static let rotate = LocalizedStringResource("photoEditor.rotate")
        static let textPrompt = LocalizedStringResource("photoEditor.textPrompt")
        static let failed = LocalizedStringResource("photoEditor.failed")
        static let ok = LocalizedStringResource("photoEditor.ok")
        static let white = LocalizedStringResource("photoEditor.white")
        static let black = LocalizedStringResource("photoEditor.black")
        static let red = LocalizedStringResource("photoEditor.red")
        static let yellow = LocalizedStringResource("photoEditor.yellow")
        static let green = LocalizedStringResource("photoEditor.green")
        static let blue = LocalizedStringResource("photoEditor.blue")
    }

    enum RoomList {
        static let newChat = LocalizedStringResource("roomList.newChat")
        static let privateChat = LocalizedStringResource("roomList.privateChat")
    }

    enum Room {
        static let tryAgain = LocalizedStringResource("room.tryAgain")
        static let messagePlaceholder = LocalizedStringResource("room.composerPlaceholder")
        static let send = LocalizedStringResource("room.send")
        static let sendFailedTitle = LocalizedStringResource("room.sendFailedTitle")
        static let editingMessage = LocalizedStringResource("room.editingMessage")
        static let doneEditing = LocalizedStringResource("folders.done")

        static func participants(_ count: Int) -> LocalizedStringResource {
            LocalizedStringResource("room.participants", defaultValue: "\(count) participants")
        }
    }

    enum Delivery {
        static let sending = LocalizedStringResource("message.delivery.sending")
        static let sent = LocalizedStringResource("message.delivery.sent")
        static let read = LocalizedStringResource("message.delivery.read")
    }

    enum MessageMenu {
        static let copy = LocalizedStringResource("message.menu.copy")
        static let reply = LocalizedStringResource("message.menu.reply")
        static let edited = LocalizedStringResource("message.edited")
        static let edit = LocalizedStringResource("message.menu.edit")
        static let delete = LocalizedStringResource("message.menu.delete")
        static let deleteConfirmTitle = LocalizedStringResource("message.menu.deleteConfirmTitle")
        static let deleteConfirmMessage = LocalizedStringResource("message.menu.deleteConfirmMessage")
        static let addReaction = LocalizedStringResource("message.menu.addReaction")
        static let removeReaction = LocalizedStringResource("message.menu.removeReaction")
        static let emoji = LocalizedStringResource("group.actions.emoji")
    }
}

enum CoreStrings {
    enum Preview {
        static let deleted = LocalizedStringResource("preview.deleted")
        static let unreadable = LocalizedStringResource("preview.unreadable")
    }

    enum Reply {
        static let unavailable = LocalizedStringResource("reply.unavailable")
    }
}

extension String {
    init(app resource: LocalizedStringResource) { self.init(localized: resource) }
}

extension EnvironmentValues {
    @Entry var appLock: AppLock?
}
#endif
