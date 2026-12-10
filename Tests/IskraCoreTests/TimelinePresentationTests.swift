import Foundation
import Observation
import Synchronization
import Testing
@testable import IskraCore

@Suite @MainActor
struct TimelinePresentationTests {
    private func text(_ id: String, _ body: String) -> TimelineRow {
        .message(Message(id: id, kind: .text(body), senderID: "@me:test", senderName: "Me",
                         senderAvatarURL: nil, isOwn: true, timestamp: .distantPast,
                         delivery: nil, isEdited: false, reactions: []))
    }

    @Test func editingOnlyInvalidatesTheEditedBubble() throws {
        let list = TimelinePresentation()
        let other = text("a", "One")
        list.publish([other, text("b", "Two")], identity: { $0.id })
        let first = try #require(list.position(for: "a")).content
        let second = try #require(list.position(for: "b")).content
        let listChanged = Mutex(false)
        let firstChanged = Mutex(false)
        let secondChanged = Mutex(false)
        withObservationTracking { _ = list.positions } onChange: { listChanged.withLock { $0 = true } }
        withObservationTracking { _ = first.row } onChange: { firstChanged.withLock { $0 = true } }
        withObservationTracking { _ = second.row } onChange: { secondChanged.withLock { $0 = true } }

        let edited = text("b", "Edited")
        list.publish([other, edited], identity: { $0.id })
        #expect(!listChanged.withLock { $0 })
        #expect(!firstChanged.withLock { $0 })
        #expect(secondChanged.withLock { $0 })
        #expect(second.row == edited)
    }

    @Test func echoAndPrependKeepTheBubbleAndUpdateItsPosition() throws {
        let list = TimelinePresentation()
        list.publish([text("pending", "Hi")], identity: { $0.id })
        let pending = try #require(list.position(for: "pending")).content
        let echo = text("server", "Hi")
        list.publish([.unreadDivider, echo], identity: { $0.id == "server" ? "pending" : $0.id })
        let position = try #require(list.position(for: "pending"))
        #expect(position.content === pending)
        #expect(pending.row == echo)
        #expect(position.eventID == "server")
        #expect(position.index == 1)
        #expect(position.opensDay)

        list.publish([], identity: { $0.id })
        #expect(list.positions.isEmpty)
        #expect(list.position(for: "pending") == nil)
    }
}
