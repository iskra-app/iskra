#if DEBUG || ISKRA_X_STANDALONE
#if !ISKRA_X_STANDALONE
import IskraCore
#endif
import Foundation
import Observation

@MainActor @Observable
final class IskraXGroupDrafts {
    typealias Wire = IskraXGroupWire

    struct Draft {
        var text = ""
        var revision: UInt64 = 0
        var focused = false
        var editedWhileFocused = false
        var failed = false
        fileprivate var pending: Write?

        mutating func focus(_ value: Bool) {
            if focused != value { editedWhileFocused = false }
            focused = value
        }

        mutating func change(_ value: String) {
            guard !text.utf8.elementsEqual(value.utf8) else { return }
            text = value
            revision &+= 1
            if focused { editedWhileFocused = true }
            pending = Write(revision: revision, text: value)
            failed = false
        }

        mutating func restore(_ value: String, readAt observedRevision: UInt64) {
            guard revision == observedRevision, pending == nil, !editedWhileFocused else { return }
            text = value
        }

        mutating func saved(revision savedRevision: UInt64) {
            guard pending?.revision == savedRevision else { return }
            pending = nil
            failed = false
        }
    }

    fileprivate struct Write {
        let revision: UInt64
        let text: String
        var nonce: String?
    }

    private let account: IskraXAccountClient
    private(set) var rooms: [String: Draft] = [:]
    @ObservationIgnored private var writers: [String: Task<Void, Never>] = [:]
    @ObservationIgnored private var immediate: Set<String> = []

    init(account: IskraXAccountClient) { self.account = account }

    func restore(_ room: String) async throws {
        let revision = rooms[room]?.revision ?? 0
        let response = try await Wire.send(.init(command: "get_draft", room: room), via: account)
        guard response.shared != nil else { throw Wire.Failure.invalid }
        rooms[room, default: Draft()].restore(response.draft ?? "", readAt: revision)
    }

    func focus(_ value: Bool, in room: String) {
        rooms[room, default: Draft()].focus(value)
    }

    func change(_ text: String, in room: String) {
        rooms[room, default: Draft()].change(text)
        schedule(room)
    }

    @discardableResult
    func flush(_ room: String) async -> Bool {
        guard rooms[room]?.pending != nil else { return true }
        immediate.insert(room)
        schedule(room)
        await writers[room]?.value
        immediate.remove(room)
        return rooms[room]?.pending == nil
    }

    @discardableResult
    func flushAll() async -> Bool {
        var saved = true
        for room in Array(rooms.keys) {
            if !(await flush(room)) { saved = false }
        }
        return saved
    }

    private func schedule(_ room: String) {
        guard writers[room] == nil, rooms[room]?.pending != nil else { return }
        writers[room] = Task {
            await write(room)
            writers[room] = nil
        }
    }

    private func write(_ room: String) async {
        while let write = rooms[room]?.pending {
            if !immediate.contains(room) {
                try? await Task.sleep(for: .milliseconds(350))
                if rooms[room]?.pending?.revision != write.revision { continue }
            }
            do {
                let nonce = try write.nonce ?? IskraXNativeConversationClient.nonce()
                rooms[room]?.pending?.nonce = nonce
                let text = write.text.isEmpty ? nil : write.text
                let request = Wire.Request(command: "set_draft", room: room, nonce: nonce, text: text)
                let response = try await Wire.send(request, via: account)
                guard response.shared != nil, (response.draft ?? "").utf8.elementsEqual(write.text.utf8) else {
                    throw Wire.Failure.invalid
                }
                rooms[room]?.saved(revision: write.revision)
            } catch {
                guard rooms[room]?.pending?.revision == write.revision else { continue }
                rooms[room]?.failed = true
                return
            }
        }
    }
}
#endif
