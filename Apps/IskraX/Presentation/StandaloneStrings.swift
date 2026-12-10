#if ISKRA_X_STANDALONE
import Foundation
import IskraDesign
import SwiftUI

enum Strings {
    enum SignIn {
        static let createAccount = LocalizedStringResource("signIn.createAccount")
        static let signIn = LocalizedStringResource("signIn.signIn")
        static let tagline = LocalizedStringResource("signIn.tagline")
    }
    enum Connection { static let offline = LocalizedStringResource("connection.offline") }
    enum Account {
        static let settings = LocalizedStringResource("account.settings")
        static let signOut = LocalizedStringResource("account.signOut")
        static let edit = LocalizedStringResource("account.edit")
        static let nameHeader = LocalizedStringResource("account.nameHeader")
        static let namePlaceholder = LocalizedStringResource("account.namePlaceholder")
        static let save = LocalizedStringResource("account.save")
    }
    enum Picture {
        static let edit = LocalizedStringResource("picture.edit")
        static let change = LocalizedStringResource("picture.change")
        static let remove = LocalizedStringResource("picture.remove")
    }
    enum AvatarCrop {
        static let title = LocalizedStringResource("avatarCrop.title")
        static let zoom = LocalizedStringResource("avatarCrop.zoom")
        static let cancel = LocalizedStringResource("avatarCrop.cancel")
        static let done = LocalizedStringResource("avatarCrop.done")
    }
    enum Accounts { static let add = LocalizedStringResource("accounts.add") }
    enum Notifications {
        static let system = LocalizedStringResource("notifications.system")
        static let systemOn = LocalizedStringResource("notifications.systemOn")
        static let systemOff = LocalizedStringResource("notifications.systemOff")
        static let systemUnknown = LocalizedStringResource("notifications.systemUnknown")
        static let openSystem = LocalizedStringResource("notifications.openSystem")
        static let allow = LocalizedStringResource("notifications.allow")
    }
    enum Settings {
        static let lockEnable = LocalizedStringResource("settings.lockEnable")
        static let connection = LocalizedStringResource("settings.connection")
        static let security = LocalizedStringResource("settings.security")
        static let appearance = LocalizedStringResource("settings.appearance")
        static let language = LocalizedStringResource("settings.language")
        static let languageHelp = LocalizedStringResource("settings.language.help")
        static let languageRestartTitle = LocalizedStringResource("settings.language.restartTitle")
        static let languageRestart = LocalizedStringResource("settings.language.restart")
        static let languageRestartLater = LocalizedStringResource("settings.language.restartLater")
        static let languageRestartMessage = LocalizedStringResource("settings.language.restartMessage")
        static let languageSystem = LocalizedStringResource("settings.language.system")
        static let reactions = LocalizedStringResource("settings.reactions")
        static let chats = LocalizedStringResource("settings.chats")
        static let notifications = LocalizedStringResource("settings.notifications")
        static let media = LocalizedStringResource("settings.media")
        static let storage = LocalizedStringResource("settings.storage")
        static let about = LocalizedStringResource("settings.about")
        static let lockTimeout = LocalizedStringResource("settings.lockTimeout")
        static func lockTimeoutLabel(_ timeout: AppLockTimeout) -> LocalizedStringResource {
            switch timeout {
            case .immediately: LocalizedStringResource("settings.lockTimeout.immediately")
            case .afterMinute: LocalizedStringResource("settings.lockTimeout.afterMinute")
            case .afterFiveMinutes: LocalizedStringResource("settings.lockTimeout.afterFiveMinutes")
            }
        }
    }
    enum Recovery { static let close = LocalizedStringResource("recovery.close") }
    enum Encryption {
        static let copyKey = LocalizedStringResource("encryption.copyKey")
        static let keyCopied = LocalizedStringResource("encryption.keyCopied")
    }

    enum Folders {
        static let title = LocalizedStringResource("folders.title")
        static let add = LocalizedStringResource("folders.add")
        static let cancel = LocalizedStringResource("folders.cancel")
        static let done = LocalizedStringResource("folders.done")
        static let addToFolder = LocalizedStringResource("folders.addToFolder")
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
        static let title = LocalizedStringResource("qr.title")
        static let scan = LocalizedStringResource("qr.scan")
        static let noCamera = LocalizedStringResource("qr.noCamera")
    }

    enum Appearance {
        /// The one heading over light-or-dark, the colour and the wash: three answers to "what is
        /// the app painted in", kept in one card.
        static let themeAndColors = LocalizedStringResource("appearance.themeAndColors")
        /// The names of the two lines under it on a Mac, where a setting is named on its left.
        static let theme = LocalizedStringResource("appearance.theme")
        static let accent = LocalizedStringResource("appearance.accent")
        /// The heading over the faces picker — the same question the first run asks.
        static let avatars = LocalizedStringResource("appearance.avatars")

        /// Light, dark, or the system's own. A `switch` with no `default`, for the same reason
        /// the colours below have none: a fourth mode should stop the build, not ship unnamed.
        static func mode(_ mode: AppearanceMode) -> LocalizedStringResource {
            switch mode {
            case .system: LocalizedStringResource("appearance.mode.system")
            case .light: LocalizedStringResource("appearance.mode.light")
            case .dark: LocalizedStringResource("appearance.mode.dark")
            }
        }

        /// The switch that turns the plain column on or off — see `MessageLayout.compact`.
        static let compact = LocalizedStringResource("appearance.compact")

        /// The switch that washes the accent across the whole interface — see
        /// `AccentTheme.tintsInterfaceKey`.
        static let tintInterface = LocalizedStringResource("appearance.tintInterface")

        /// What lies behind a conversation — see `Wallpaper`.
        static let wallpaper = LocalizedStringResource("appearance.wallpaper")
        static let wallpaperDimming = LocalizedStringResource("appearance.wallpaperDimming")
        /// The same slider in the light theme, where it takes the wallpaper towards white.
        static let wallpaperLightening = LocalizedStringResource("appearance.wallpaperLightening")
        static let wallpaperChoose = LocalizedStringResource("appearance.wallpaperChoose")

        /// The name of a wallpaper, which is the only thing a picture can be read out as. A
        /// `switch` with no `default`, for the same reason the colours below have none: a seventh
        /// gradient should stop the build rather than ship unnamed.
        static func wallpaperName(_ wallpaper: Wallpaper) -> LocalizedStringResource {
            switch wallpaper {
            case .none: LocalizedStringResource("appearance.wallpaper.none")
            case .sunset: LocalizedStringResource("appearance.wallpaper.sunset")
            case .sea: LocalizedStringResource("appearance.wallpaper.sea")
            case .forest: LocalizedStringResource("appearance.wallpaper.forest")
            case .dusk: LocalizedStringResource("appearance.wallpaper.dusk")
            case .sand: LocalizedStringResource("appearance.wallpaper.sand")
            case .night: LocalizedStringResource("appearance.wallpaper.night")
            case .photo: LocalizedStringResource("appearance.wallpaper.photo")
            }
        }

        /// Four lines of a conversation that never happened, so that a colour can be judged as
        /// what it will actually be — the fill behind everything the user ever says — rather than
        /// as a circle on a settings screen. The second one is theirs, and is the one painted.
        static let previewAsk = LocalizedStringResource("appearance.previewAsk")
        static let previewAnswer = LocalizedStringResource("appearance.previewAnswer")
        static let previewReply = LocalizedStringResource("appearance.previewReply")

        /// A second line from the same person, so that the preview contains a *run*. Without one
        /// there is nothing for the compact layout's header to sit over, and the preview would
        /// fail to show the one thing that layout does.
        static let previewFollowUp = LocalizedStringResource("appearance.previewFollowUp")

        /// Who the other person in the invented conversation is. The bubbles never say — the side
        /// of the screen does — and the compact column has nothing else to say it with. The
        /// reader's own line borrows `Message.Spoken.you` rather than a second word meaning the
        /// same thing.
        static let previewSender = LocalizedStringResource("appearance.previewSender")

        /// What the whole little exchange is called, for VoiceOver, which should hear one thing
        /// and not be walked through an invented conversation on its way to the colours.
        static let previewLabel = LocalizedStringResource("appearance.previewLabel")

        /// The name of a colour, which is the only thing a swatch can be read out as: a
        /// circle of colour has nothing for VoiceOver to say, and "button" is not an answer.
        ///
        /// A `switch` with no `default`, deliberately. An eighth colour added to
        /// `AccentTheme` should stop the build here, rather than ship as a swatch nobody
        /// can name.
        static func color(_ theme: AccentTheme) -> LocalizedStringResource {
            switch theme {
            case .red: LocalizedStringResource("appearance.color.red")
            case .orange: LocalizedStringResource("appearance.color.orange")
            case .yellow: LocalizedStringResource("appearance.color.yellow")
            case .green: LocalizedStringResource("appearance.color.green")
            case .cyan: LocalizedStringResource("appearance.color.cyan")
            case .blue: LocalizedStringResource("appearance.color.blue")
            case .violet: LocalizedStringResource("appearance.color.violet")
            case .mono: LocalizedStringResource("appearance.color.mono")
            }
        }
    }

    enum About {
        static let title = LocalizedStringResource("about.title")

        /// One sentence under the icon: what the app is.
        static let tagline = LocalizedStringResource("about.tagline")

        /// The version people quote, `0.1.0`.
        static let version = LocalizedStringResource("about.version")
        /// The build number, with the commit it was built from — see `AppVersion.buildWithCommit`.
        static let build = LocalizedStringResource("about.build")
        /// Which machine, with the OS in brackets after it — the two facts a bug report is
        /// useless without, and the two nobody can answer from memory.
        static let device = LocalizedStringResource("about.device")

        /// The app's own page. The address is shown under the label rather than hidden behind
        /// it: a link whose destination is invisible is one nobody presses.
        static let website = LocalizedStringResource("about.website")
        /// Where the code is. Shown with its address for the same reason as `website`.
        static let sourceCode = LocalizedStringResource("about.sourceCode")

        /// The row that leads to `LicensesView`, and that screen's title.
        static let licences = LocalizedStringResource("about.licences")

        /// The GPL's "appropriate legal notices" (sections 0 and 5(d)): an interactive program
        /// under it has to say who holds the copyright, that it is free software under the GPL,
        /// and that there is no warranty — on a screen, not only in a file in the repository.
        static let copyright = LocalizedStringResource("about.copyright")
        static let freeSoftware = LocalizedStringResource("about.freeSoftware")
    }

    enum Licences {
        /// Over the projects Iskra is made from, below Iskra's own licence.
        static let builtOn = LocalizedStringResource("licences.builtOn")
        /// The section 7 permission that lets the app be published in app stores at all.
        static let storePermission = LocalizedStringResource("licences.storePermission")
        /// From the text of a licence to the project it belongs to.
        static let projectPage = LocalizedStringResource("licences.projectPage")
    }

    enum Reactions {
        static let quick = LocalizedStringResource("reactions.quick")
        /// Names the *gesture*, not the setting: an emoji nobody knows how to send is a
        /// preference about nothing.
        static let quickHelp = LocalizedStringResource("reactions.quickHelp")

        /// The "+" at the end of the bar of six, which opens all the rest. Said out loud only —
        /// on screen it is a plus sign, because a word there would be as wide as three emoji.
        static let more = LocalizedStringResource("reactions.more")

        /// Closing that panel when it is a sheet on the settings screen rather than a pane
        /// hanging off a message. Over a message there is nothing to write this on — the way out
        /// is a tap anywhere else.
        static let cancel = LocalizedStringResource("reactions.cancel")

        /// The groups the panel of every emoji is divided into — see `EmojiCatalog`. Each is a
        /// heading in the grid and the name VoiceOver gives the tab that jumps to it.
        static let recent = LocalizedStringResource("reactions.recent")
        static let smileys = LocalizedStringResource("reactions.smileys")
        static let animals = LocalizedStringResource("reactions.animals")
        static let food = LocalizedStringResource("reactions.food")
        static let activity = LocalizedStringResource("reactions.activity")
        static let places = LocalizedStringResource("reactions.places")
        static let objects = LocalizedStringResource("reactions.objects")
        static let symbols = LocalizedStringResource("reactions.symbols")
        static let flags = LocalizedStringResource("reactions.flags")
    }

    enum Profile {
        static let share = LocalizedStringResource("profile.share")
        static let search = LocalizedStringResource("profile.search")
    }
    enum Thread {
        static let title = LocalizedStringResource("thread.title")
        static let replyInThread = LocalizedStringResource("thread.replyInThread")
        static func replies(_ count: Int) -> LocalizedStringResource {
            LocalizedStringResource("thread.replies", defaultValue: "\(count) replies")
        }
    }

    enum Message {
        static let forwarded = LocalizedStringResource("message.forwarded")
        enum Forward {
            static let title = LocalizedStringResource("message.forward.title")
            static let prompt = LocalizedStringResource("message.forward.prompt")
            static let cancel = LocalizedStringResource("message.forward.cancel")
            static let comment = LocalizedStringResource("message.forward.comment")
            static let send = LocalizedStringResource("message.forward.send")
        }
        enum Selection {
            static let cancel = LocalizedStringResource("message.selection.cancel")
            static let deleteTitle = LocalizedStringResource("message.selection.deleteTitle")
            static let deleteMessage = LocalizedStringResource("message.selection.deleteMessage")
            static func count(_ count: Int) -> LocalizedStringResource {
                LocalizedStringResource("message.selection.count", defaultValue: "\(count) selected")
            }
        }
        enum Spoken { static let you = LocalizedStringResource("message.spoken.you") }
        enum Menu {
            static let addReaction = MessageMenu.addReaction
            static let removeReaction = MessageMenu.removeReaction
            static let moreReactions = LocalizedStringResource("message.menu.moreReactions")
            static let close = LocalizedStringResource("message.menu.close")
            static let select = LocalizedStringResource("message.menu.select")
            static let selectText = LocalizedStringResource("message.menu.selectText")
            static let copy = LocalizedStringResource("message.menu.copy")
            static let forward = LocalizedStringResource("message.menu.forward")
            static let delete = LocalizedStringResource("message.menu.delete")
            static func sentAt(_ date: String) -> LocalizedStringResource {
                LocalizedStringResource("message.menu.sentAt", defaultValue: "Sent \(date)")
            }
            static func reaction(_ key: String, _ count: Int) -> LocalizedStringResource {
                LocalizedStringResource("message.menu.reaction", defaultValue: "\(key), \(count) people")
            }
            static func reactors(_ count: Int) -> LocalizedStringResource {
                LocalizedStringResource("message.menu.reactors", defaultValue: "\(count) reactions")
            }
        }
    }

    enum Chats {
        static let threads = LocalizedStringResource("chats.threads")
        static let threadsHelp = LocalizedStringResource("chats.threadsHelp")
        static let threadsAlways = LocalizedStringResource("chats.threadsAlways")
        static let threadsLargeRooms = LocalizedStringResource("chats.threadsLargeRooms")
        static let threadsNever = LocalizedStringResource("chats.threadsNever")
        static let threadsHideReplies = LocalizedStringResource("chats.threadsHideReplies")
        static let title = LocalizedStringResource("chats.title")
        static let keyboardSection = LocalizedStringResource("chats.keyboardSection")
        static let commandReturn = LocalizedStringResource("chats.commandReturn")
        static let commandReturnOnHelp = LocalizedStringResource("chats.commandReturnOnHelp")
        static let commandReturnOffHelp = LocalizedStringResource("chats.commandReturnOffHelp")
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
        static let title = LocalizedStringResource("roomList.title")
        static let emptyTitle = LocalizedStringResource("roomList.emptyTitle")
        static let emptyMessage = LocalizedStringResource("roomList.emptyMessage")
        static let clearSearch = LocalizedStringResource("roomList.clearSearch")
        static let searchPrompt = LocalizedStringResource("roomList.searchPrompt")
        static let newConversation = LocalizedStringResource("roomList.newConversation")
        static let newChat = LocalizedStringResource("roomList.newChat")
        static let newRoom = LocalizedStringResource("roomList.newRoom")
        static let privateChat = LocalizedStringResource("roomList.privateChat")
        static let pinned = LocalizedStringResource("roomList.pinned")
        static let hasUnread = LocalizedStringResource("roomList.hasUnread")
        static func draft(_ text: String) -> LocalizedStringResource {
            LocalizedStringResource("roomList.draft", defaultValue: "Draft: \(text)")
        }
        enum Peek {
            static let peek = LocalizedStringResource("roomList.peek.peek")
            static let open = LocalizedStringResource("roomList.peek.open")
            static let markRead = LocalizedStringResource("roomList.peek.markRead")
            static let markUnread = LocalizedStringResource("roomList.peek.markUnread")
            static let staysUnread = LocalizedStringResource("roomList.peek.staysUnread")
            static let close = LocalizedStringResource("roomList.peek.close")
        }
        enum Swipe {
            static let pin = LocalizedStringResource("roomList.swipe.pin")
            static let unpin = LocalizedStringResource("roomList.swipe.unpin")
            static let archive = LocalizedStringResource("roomList.swipe.archive")
            static let unarchive = LocalizedStringResource("roomList.swipe.unarchive")
        }
        enum New {
            static let createRoom = LocalizedStringResource("roomList.new.createRoom")
            static let publicRooms = LocalizedStringResource("roomList.new.publicRooms")
            static let roomsPrompt = LocalizedStringResource("roomList.new.roomsPrompt")
            static let noRooms = LocalizedStringResource("roomList.new.noRooms")
            static let create = LocalizedStringResource("roomList.new.create")
            static let searchPrompt = LocalizedStringResource("roomList.new.searchPrompt")
            static let yourChats = LocalizedStringResource("roomList.new.yourChats")
            static let nobodyFound = LocalizedStringResource("roomList.new.nobodyFound")
            static let willBeEncrypted = LocalizedStringResource("roomList.new.willBeEncrypted")
        }
    }

    enum Recording { static let cancel = LocalizedStringResource("recording.cancel") }

    enum Room {
        enum Tabs {
            static let members = LocalizedStringResource("room.tabs.members")
            static let media = LocalizedStringResource("room.tabs.media")
            static let voice = LocalizedStringResource("room.tabs.voice")
            static let videoNotes = LocalizedStringResource("room.tabs.videoNotes")
            static let files = LocalizedStringResource("room.tabs.files")
            static let links = LocalizedStringResource("room.tabs.links")
            static let label = LocalizedStringResource("room.tabs.label")
        }
        static let searchInChat = LocalizedStringResource("room.searchInChat")
        static let searchPrompt = LocalizedStringResource("room.searchPrompt")
        static let replyingTo = LocalizedStringResource("room.replyingTo")
        static let today = LocalizedStringResource("room.today")
        static let attachBack = LocalizedStringResource("room.attachBack")
        enum Manage { static let namePlaceholder = LocalizedStringResource("room.manage.namePlaceholder") }
        static let detailsTitle = LocalizedStringResource("room.detailsTitle")
        static let tryAgain = LocalizedStringResource("room.tryAgain")
        static let messagePlaceholder = LocalizedStringResource("room.composerPlaceholder")
        static let yesterday = LocalizedStringResource("room.yesterday")
        static let send = LocalizedStringResource("room.send")
        static let attach = LocalizedStringResource("room.attach")
        static let attachPhoto = LocalizedStringResource("room.attachPhoto")
        static let attachFile = LocalizedStringResource("room.attachFile")
        static let recordVoice = LocalizedStringResource("voice.record")
        static let emptyTitle = LocalizedStringResource("room.emptyTitle")
        static let loadFailedTitle = LocalizedStringResource("room.loadFailedTitle")
        static let loadFailedMessage = LocalizedStringResource("room.loadFailedMessage")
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

    enum Poll {
        static let retract = LocalizedStringResource("poll.retract")
        static let kind = LocalizedStringResource("poll.kind")
        static let kindAnonymous = LocalizedStringResource("poll.kindAnonymous")
        static let ended = LocalizedStringResource("poll.ended")
        static let multiple = LocalizedStringResource("poll.multiple")
        static let noVotes = LocalizedStringResource("poll.noVotes")
        static let hiddenUntilEnd = LocalizedStringResource("poll.hiddenUntilEnd")
        static let chosen = LocalizedStringResource("poll.chosen")
        static let end = LocalizedStringResource("poll.end")
        static let endConfirmTitle = LocalizedStringResource("poll.endConfirmTitle")
        static let endConfirmMessage = LocalizedStringResource("poll.endConfirmMessage")
        static let attach = LocalizedStringResource("poll.attach")
        static let newTitle = LocalizedStringResource("poll.newTitle")
        static let question = LocalizedStringResource("poll.question")
        static let questionPlaceholder = LocalizedStringResource("poll.questionPlaceholder")
        static let answers = LocalizedStringResource("poll.answers")
        static let answerPlaceholder = LocalizedStringResource("poll.answerPlaceholder")
        static let addAnswer = LocalizedStringResource("poll.addAnswer")
        static let removeAnswer = LocalizedStringResource("poll.removeAnswer")
        static let settings = LocalizedStringResource("poll.settings")
        static let allowMultiple = LocalizedStringResource("poll.allowMultiple")
        static let anonymous = LocalizedStringResource("poll.anonymous")
        static let anonymousFooter = LocalizedStringResource("poll.anonymousFooter")
        static let send = LocalizedStringResource("poll.send")
        static func voters(_ count: Int) -> LocalizedStringResource {
            LocalizedStringResource("poll.voters", defaultValue: "\(count) votes")
        }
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
    init(app resource: LocalizedStringResource) { self = AppLanguage.resolve(resource) }
}

extension EnvironmentValues {
    @Entry var appLock: AppLock?
}
#endif
