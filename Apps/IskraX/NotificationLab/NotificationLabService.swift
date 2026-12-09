import Foundation
import Synchronization
import UserNotifications

/// Used by the signed lab extension and its simulator-only callback probe.
/// No app SDK, shared container, credentials or application payload fields.
final class NotificationLabService: UNNotificationServiceExtension, @unchecked Sendable {
    static let neutralTitle = "Iskra X"
    static let neutralBody = "New message"

    private struct Delivery: @unchecked Sendable {
        let id = UUID()
        let handler: (UNNotificationContent) -> Void

        func deliver() {
            let neutral = UNMutableNotificationContent()
            neutral.title = NotificationLabService.neutralTitle
            neutral.body = NotificationLabService.neutralBody
            handler(neutral)
        }
    }

    private let pending = Mutex<Delivery?>(nil)
    private let simulatedWork: Duration
    private let deadline: Duration

    override convenience init() {
        self.init(simulatedWork: .zero, deadline: .seconds(1))
    }

    init(simulatedWork: Duration, deadline: Duration) {
        self.simulatedWork = simulatedWork
        self.deadline = deadline
        super.init()
    }

    override func didReceive(_ request: UNNotificationRequest,
                             withContentHandler contentHandler: @escaping (UNNotificationContent) -> Void) {
        let delivery = Delivery(handler: contentHandler)
        let previous = pending.withLock { state in
            let previous = state
            state = delivery
            return previous
        }
        previous?.deliver()
        guard simulatedWork > .zero else { finish(id: delivery.id); return }
        schedule(id: delivery.id, after: simulatedWork)
        schedule(id: delivery.id, after: deadline)
    }

    override func serviceExtensionTimeWillExpire() { finish() }

    private func schedule(id: UUID, after delay: Duration) {
        Task.detached { [weak self] in
            try? await Task.sleep(for: delay)
            self?.finish(id: id)
        }
    }

    private func finish(id: UUID? = nil) {
        let delivery = pending.withLock { state -> Delivery? in
            guard id == nil || id == state?.id else { return nil }
            let delivery = state
            state = nil
            return delivery
        }
        delivery?.deliver()
    }
}
