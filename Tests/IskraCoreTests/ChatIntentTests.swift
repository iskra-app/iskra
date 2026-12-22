import Foundation
import Testing
@testable import IskraCore

@Suite("Chats in Shortcuts")
@MainActor
struct ChatIntentTests {
    private let first = ChatDirectoryEntry(id: "!room", name: "One", accountID: "one")
    private let second = ChatDirectoryEntry(id: "!room", name: "Two", accountID: "two")

    private func withDirectory(_ check: @MainActor (UserDefaults) async throws -> Void) async throws {
        let suite = "iskra.intent-tests.\(UUID())"
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        ChatDirectory.writeDirectory([first, second], to: defaults)
        try await check(defaults)
    }

    @Test("locking hides chat names and a cancelled prompt leaves neither an open request nor a message")
    func locked() async throws {
        try await withDirectory { defaults in
            #expect(ChatIntents.entries(in: defaults) == [first, second])
            let lock = AppLock(defaults: defaults)
            lock.isEnabled = true
            #expect(ChatIntents.entries(in: defaults).isEmpty)
            var prompts = 0
            for message in [nil, "waiting"] {
                await #expect(throws: ChatIntents.Failure.locked) {
                    try await ChatIntents.perform(id: first.entityID, message: message, in: defaults) {
                        prompts += 1
                        return false
                    }
                }
            }
            #expect(prompts == 2)
            #expect(ChatDirectory.takePendingOpenRequest(from: defaults) == nil)
            #expect(ChatDirectory.outbox(from: defaults).isEmpty)
        }
    }

    @Test("an approved action is bound to the selected account and leaves the lock in place")
    func authenticated() async throws {
        try await withDirectory { defaults in
            AppLock(defaults: defaults).isEnabled = true
            try await ChatIntents.perform(id: second.entityID, message: "hello", in: defaults) { true }
            #expect(ChatDirectory.outbox(from: defaults) == [.init(roomID: "!room", text: "hello", accountID: "two")])
            #expect(ChatDirectory.takePendingOpenRequest(from: defaults) == .init(roomID: "!room", accountID: "two"))
            #expect(ChatIntents.entries(in: defaults).isEmpty)
        }
    }

    @Test("leaving an account during authentication cancels a cached request")
    func removedWhileWaiting() async throws {
        try await withDirectory { defaults in
            AppLock(defaults: defaults).isEnabled = true
            await #expect(throws: ChatIntents.Failure.unavailable) {
                try await ChatIntents.perform(id: second.entityID, message: "hello", in: defaults) {
                    ChatDirectory.forget(account: "two", in: defaults, faces: nil)
                    return true
                }
            }
            #expect(ChatDirectory.takePendingOpenRequest(from: defaults) == nil)
            #expect(ChatDirectory.outbox(from: defaults).isEmpty)
        }
    }

    @Test("a bare room resolves only with one current sender")
    func legacy() async throws {
        try await withDirectory { defaults in
            let bare = ChatDirectoryEntry(id: "!old", name: "Legacy")
            ChatDirectory.writeDirectory([first, second, bare], to: defaults)
            let entries = ChatIntents.entries(in: defaults)
            #expect(entries == [first, second])
            #expect(ChatIntents.resolve(first.entityID, in: entries) == first)
            #expect(ChatIntents.resolve(first.id, in: entries) == nil)
            #expect(ChatIntents.resolve(bare.id, in: [bare]) == nil)
            await #expect(throws: ChatIntents.Failure.unavailable) {
                try await ChatIntents.perform(id: first.id, message: "hello", in: defaults) { false }
            }
            #expect(ChatDirectory.outbox(from: defaults).isEmpty)
            #expect(ChatDirectory.takePendingOpenRequest(from: defaults) == nil)
            ChatDirectory.writeDirectory([first], to: defaults)
            try await ChatIntents.perform(id: first.id, message: nil, in: defaults) { false }
            #expect(ChatDirectory.takePendingOpenRequest(from: defaults) == .init(roomID: "!room", accountID: "one"))
            #expect(ChatDirectory.outbox(from: defaults).isEmpty)
        }
    }

    @Test("an unavailable App Group yields no suggestions and cannot accept a message")
    func noGroup() async {
        #expect(ChatIntents.entries(in: nil).isEmpty)
        await #expect(throws: ChatIntents.Failure.locked) {
            try await ChatIntents.perform(id: first.entityID, message: "hello", in: nil) { true }
        }
    }
}
