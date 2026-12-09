#if ISKRA_X_STANDALONE && os(iOS)
import SwiftUI
import UIKit
import UserNotifications

@MainActor @Observable
final class IskraXPushRegistration {
    enum Status { case waiting, registered, refused }

    static let shared = IskraXPushRegistration()
    static var probeRequested: Bool { CommandLine.arguments.contains("--verify-iskra-x-apns") }
    private(set) var status = Status.waiting
    private var requested = false

    func refreshPermission() async {
        let permission = await UNUserNotificationCenter.current().notificationSettings().authorizationStatus
        if permission == .authorized || permission == .provisional || permission == .ephemeral {
            register()
        }
    }

    func register() {
        guard !requested else { return }
        requested = true
        status = .waiting
        UIApplication.shared.registerForRemoteNotifications()
    }

    func complete(registered: Bool) {
        requested = registered
        status = registered ? .registered : .refused
    }

    func runProbe() async -> Never {
        register()
        let deadline = ContinuousClock.now + .seconds(25)
        while status == .waiting && ContinuousClock.now < deadline {
            try? await Task.sleep(for: .milliseconds(150))
        }
        let result = switch status {
        case .registered: "registration verified"
        case .refused: "registration refused"
        case .waiting: "registration timed out"
        }
        FileHandle.standardOutput.write(Data("Iskra X APNs: \(result)\n".utf8))
        exit(status == .registered ? 0 : 1)
    }
}

@MainActor
final class IskraXPushDelegate: NSObject, UIApplicationDelegate {
    func application(_ application: UIApplication, didRegisterForRemoteNotificationsWithDeviceToken deviceToken: Data) {
        IskraXPushRegistration.shared.complete(registered: !deviceToken.isEmpty)
    }

    func application(_ application: UIApplication, didFailToRegisterForRemoteNotificationsWithError error: any Error) {
        IskraXPushRegistration.shared.complete(registered: false)
    }
}
#endif
