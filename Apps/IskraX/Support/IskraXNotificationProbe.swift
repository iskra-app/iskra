#if DEBUG && targetEnvironment(simulator)
import Foundation
import UserNotifications

/// Runs only in a dedicated simulator. Send the fixture with `simctl push` after `ready`.
@MainActor
enum IskraXNotificationProbe {
    static var wasRequested: Bool { CommandLine.arguments.contains("--probe-iskra-x-notifications") }
    private static let presenter = Presenter()
    private static let pendingID = "iskra-x-notification-probe-pending"

    private struct Failure: Error {
        let step: String
    }

    private final class Presenter: NSObject, UNUserNotificationCenterDelegate {
        nonisolated func userNotificationCenter(
            _ center: UNUserNotificationCenter,
            willPresent notification: UNNotification
        ) async -> UNNotificationPresentationOptions {
            .list
        }
    }

    static func run() async -> Never {
        let center = UNUserNotificationCenter.current()
        center.delegate = presenter
        do {
            try await verify(center)
            log("neutral remote alert and emergency notification cleanup verified")
            exit(0)
        } catch {
            center.removePendingNotificationRequests(withIdentifiers: [pendingID])
            log("failed at \((error as? Failure)?.step ?? "notification service")")
            exit(1)
        }
    }

    private static func verify(_ center: UNUserNotificationCenter) async throws {
        guard await center.pendingNotificationRequests().isEmpty,
              await center.deliveredNotifications().isEmpty else {
            throw Failure(step: "fresh simulator notifications")
        }
        guard try await center.requestAuthorization(options: [.alert, .provisional]) else {
            throw Failure(step: "provisional authorization")
        }
        let title = Bundle.main.localizedString(forKey: "push.newMessage.title", value: nil, table: nil)
        let body = Bundle.main.localizedString(forKey: "push.newMessage.body", value: nil, table: nil)
        guard title != "push.newMessage.title", body != "push.newMessage.body" else {
            throw Failure(step: "localized fallback")
        }
        let pending = UNMutableNotificationContent()
        pending.title = title
        pending.body = body
        try await center.add(.init(identifier: pendingID, content: pending,
                                   trigger: UNTimeIntervalNotificationTrigger(timeInterval: 120, repeats: false)))
        guard await center.pendingNotificationRequests().contains(where: { $0.identifier == pendingID }) else {
            throw Failure(step: "pending notification")
        }
        log("ready")

        var delivered: UNNotification?
        try await waitFor("remote delivery", seconds: 30) {
            delivered = await center.deliveredNotifications().first {
                $0.request.trigger is UNPushNotificationTrigger
            }
            return delivered != nil
        }
        guard let content = delivered?.request.content, content.title == title, content.body == body,
              content.subtitle.isEmpty, content.threadIdentifier.isEmpty, content.attachments.isEmpty else {
            throw Failure(step: "neutral remote content")
        }
        guard await center.pendingNotificationRequests().map(\.identifier) == [pendingID],
              await center.deliveredNotifications().count == 1 else {
            throw Failure(step: "isolated notification fixtures")
        }

        IskraXAccountClient.removeNotificationsForEmergencyLock()
        try await waitFor("emergency notification cleanup", seconds: 5) {
            let pending = await center.pendingNotificationRequests()
            let delivered = await center.deliveredNotifications()
            return pending.isEmpty && delivered.isEmpty
        }
    }

    private static func waitFor(_ step: String, seconds: Int, condition: () async -> Bool) async throws {
        let deadline = ContinuousClock.now + .seconds(seconds)
        while ContinuousClock.now < deadline {
            if await condition() { return }
            try await Task.sleep(for: .milliseconds(200))
        }
        throw Failure(step: step)
    }

    private static func log(_ message: String) {
        FileHandle.standardOutput.write(Data("Iskra X notifications: \(message)\n".utf8))
    }
}
#endif
