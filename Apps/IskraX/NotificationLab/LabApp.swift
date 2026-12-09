import Foundation
import SwiftUI
import Synchronization
import UserNotifications

@main
struct NotificationLabApp: App {
    var body: some Scene {
        WindowGroup {
            Text("Iskra X notification lab")
                .task { await NotificationLab.run() }
        }
    }
}

@MainActor
private enum NotificationLab {
    private enum Failure: String, Error { case syntheticContent, callbackCount, deadline, authorization, remoteAlert }
    private struct Delivery: Sendable { let neutral: Bool; let observed: ContinuousClock.Instant }
    private final class Result: Sendable {
        let deliveries = Mutex<[Delivery]>([])

        func append(_ content: UNNotificationContent) {
            deliveries.withLock { rows in
                rows.append(.init(neutral: NotificationLab.isNeutral(content), observed: .now))
            }
        }
    }

    private final class Presenter: NSObject, UNUserNotificationCenterDelegate {
        nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter,
                                                willPresent notification: UNNotification) async -> UNNotificationPresentationOptions {
            .list
        }
    }

    private static let presenter = Presenter()

    static func run() async -> Never {
        let center = UNUserNotificationCenter.current()
        center.delegate = presenter
        do {
            try await verifyCallbacks()
            log("neutral service callbacks, local deadline and system expiry verified")
            guard try await center.requestAuthorization(options: [.alert, .provisional]) else { throw Failure.authorization }
            log("ready for simulated notification")
            try await waitFor(.remoteAlert, limit: .seconds(25)) {
                let notifications = await center.deliveredNotifications()
                return notifications.contains { $0.request.trigger is UNPushNotificationTrigger }
            }
            guard let delivered = await center.deliveredNotifications().first(where: { $0.request.trigger is UNPushNotificationTrigger }) else {
                throw Failure.remoteAlert
            }
            if isNeutral(delivered.request.content) {
                log("simulator delivered the neutral extension output")
            } else if delivered.request.content.title == "Iskra X lab transport" && delivered.request.content.body == "Synthetic alert marker" {
                log("simulator delivered the original alert; extension wake not observed")
            } else {
                throw Failure.remoteAlert
            }
            center.removeAllDeliveredNotifications()
            exit(0)
        } catch {
            center.removeAllDeliveredNotifications()
            log("failed at \((error as? Failure)?.rawValue ?? "system error")")
            exit(1)
        }
    }

    private nonisolated static func isNeutral(_ content: UNNotificationContent) -> Bool {
        content.title == NotificationLabService.neutralTitle && content.body == NotificationLabService.neutralBody
            && content.subtitle.isEmpty && content.userInfo.isEmpty && content.attachments.isEmpty
            && content.threadIdentifier.isEmpty && content.categoryIdentifier.isEmpty && content.badge == nil
    }

    private static func verifyCallbacks() async throws {
        let original = UNMutableNotificationContent()
        original.title = "Synthetic original title"
        original.body = "Synthetic original body"
        original.subtitle = "Synthetic subtitle"
        original.threadIdentifier = "Synthetic thread"
        original.categoryIdentifier = "Synthetic category"
        original.badge = 12
        original.userInfo = ["aps": ["mutable-content": 1]]
        let request = UNNotificationRequest(identifier: "lab", content: original, trigger: nil)
        let immediate = NotificationLabService()
        let onTimeout = NotificationLabService(simulatedWork: .milliseconds(350), deadline: .milliseconds(110))
        let onExpiry = NotificationLabService(simulatedWork: .milliseconds(350), deadline: .seconds(1))
        let fast = Result(), timed = Result(), expired = Result()
        let started = ContinuousClock.now
        immediate.didReceive(request, withContentHandler: fast.append)
        onTimeout.didReceive(request, withContentHandler: timed.append)
        onExpiry.didReceive(request, withContentHandler: expired.append)
        onExpiry.serviceExtensionTimeWillExpire()
        onExpiry.serviceExtensionTimeWillExpire()
        try await waitFor(.deadline, limit: .seconds(2)) { timed.deliveries.withLock { !$0.isEmpty } }
        try await Task.sleep(for: .milliseconds(400))
        immediate.serviceExtensionTimeWillExpire()
        onTimeout.serviceExtensionTimeWillExpire()
        let results = [fast, timed, expired].map { $0.deliveries.withLock { $0 } }
        guard results.allSatisfy({ $0.count == 1 }) else { throw Failure.callbackCount }
        guard results.allSatisfy({ $0[0].neutral }) else { throw Failure.syntheticContent }
        guard started.duration(to: results[1][0].observed) < .milliseconds(350) else { throw Failure.deadline }
    }

    private static func waitFor(_ reason: Failure, limit: Duration, condition: () async -> Bool) async throws {
        let deadline = ContinuousClock.now + limit
        while ContinuousClock.now < deadline {
            if await condition() { return }
            try await Task.sleep(for: .milliseconds(40))
        }
        throw reason
    }

    private static func log(_ line: String) {
        FileHandle.standardOutput.write(Data("Iskra X notification lab: \(line)\n".utf8))
    }
}
