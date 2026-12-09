#if ISKRA_X_STANDALONE
import IskraDesign
import SwiftUI
import UserNotifications
#if os(iOS)
import UIKit
#else
import AppKit
#endif

struct IskraXChatSettingsView<Transports: View>: View {
    @AppStorage(ComposerReturnKey.sendsWithCommandReturnKey)
    private var sendsWithCommandReturn = ComposerReturnKey.sendsWithCommandReturnByDefault
    @AppStorage(ThreadSettings.shownKey) private var threadsShown = ThreadSettings.shown()
    @AppStorage(ThreadSettings.hidesRepliesKey) private var hidesThreadReplies = ThreadSettings.hidesRepliesByDefault
    @ViewBuilder let transports: Transports

    var body: some View {
        Form {
            if ComposerReturnKey.isOffered {
                Section {
                    Toggle(isOn: $sendsWithCommandReturn) {
                        Label(Strings.Chats.commandReturn, systemImage: "command")
                    }
                    .accentControl()
                } header: {
                    Text(Strings.Chats.keyboardSection)
                } footer: {
                    Text(sendsWithCommandReturn ? Strings.Chats.commandReturnOnHelp : Strings.Chats.commandReturnOffHelp)
                }
            }
            Section {
                Picker(selection: $threadsShown) {
                    Text(Strings.Chats.threadsAlways).tag(ThreadSettings.Shown.always)
                    Text(Strings.Chats.threadsLargeRooms).tag(ThreadSettings.Shown.inLargeRooms)
                    Text(Strings.Chats.threadsNever).tag(ThreadSettings.Shown.never)
                } label: { Label(Strings.Chats.threads, systemImage: "bubble.left.and.text.bubble.right") }
                Toggle(isOn: $hidesThreadReplies) { Text(Strings.Chats.threadsHideReplies) }
                    .disabled(threadsShown == .never)
            } footer: {
                Text(Strings.Chats.threadsHelp)
            }
            transports
        }
        .formStyle(.groupedRows)
        .navigationTitle(Text(Strings.Chats.title))
    }
}

struct IskraXNotificationSettingsView: View {
    @State private var permission: UNAuthorizationStatus?
    @Environment(\.scenePhase) private var phase
    #if os(iOS)
    private let push = IskraXPushRegistration.shared
    #endif

    var body: some View {
        Form {
            Section {
                switch permission {
                case .some(.authorized), .some(.provisional), .some(.ephemeral):
                    Label(Strings.Notifications.systemOn, systemImage: "bell.badge")
                    #if os(iOS)
                    if push.status == .registered {
                        Label("iskraX.push.registered", systemImage: "checkmark.circle")
                    } else if push.status == .refused {
                        PushRow(action: push.register) { Text("iskraX.push.retry") }
                    }
                    #endif
                case .denied:
                    Label(Strings.Notifications.systemOff, systemImage: "bell.slash")
                    PushRow(action: openSystemSettings) { Text(Strings.Notifications.openSystem) }
                case .notDetermined:
                    Label(Strings.Notifications.systemUnknown, systemImage: "bell")
                    Button {
                        Task {
                            _ = try? await UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound, .badge])
                            await readPermission()
                        }
                    } label: { Text(Strings.Notifications.allow) }
                case nil:
                    ProgressView()
                @unknown default:
                    PushRow(action: openSystemSettings) { Text(Strings.Notifications.openSystem) }
                }
            } header: {
                Text(Strings.Notifications.system)
            } footer: {
                Text("iskraX.settings.notificationsDelivery")
            }
        }
        .formStyle(.groupedRows)
        .navigationTitle(Text(Strings.Settings.notifications))
        .task(id: phase) {
            if phase == .active { await readPermission() }
        }
    }

    private func readPermission() async {
        permission = await UNUserNotificationCenter.current().notificationSettings().authorizationStatus
        #if os(iOS)
        await push.refreshPermission()
        #endif
    }

    private func openSystemSettings() {
        #if os(iOS)
        if let url = URL(string: UIApplication.openNotificationSettingsURLString) { UIApplication.shared.open(url) }
        #else
        if let url = URL(string: "x-apple.systempreferences:com.apple.Notifications-Settings.extension") {
            NSWorkspace.shared.open(url)
        }
        #endif
    }
}

struct IskraXMediaSettingsView: View {
    var body: some View {
        Form {
            Section {
                Label("iskraX.settings.attachments", systemImage: "paperclip")
            } footer: {
                Text("iskraX.settings.attachmentsHelp")
            }
            Section {
                Label("iskraX.settings.photoEditor", systemImage: "slider.horizontal.3")
            } footer: {
                Text("iskraX.settings.photoEditorHelp")
            }
        }
        .formStyle(.groupedRows)
        .navigationTitle(Text(Strings.Settings.media))
    }
}
#endif
