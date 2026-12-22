import Testing
@testable import IskraCore

@Suite("Ordered SDK updates")
@MainActor
struct SDKUpdatesTests {
    private func wait(_ signal: AsyncStream<Void>) async throws {
        try await withTimeout(.seconds(5)) {
            for await _ in signal {}
        }
    }

    @Test("verification callbacks stay in order across an asynchronous handler")
    func orderedEvents() async throws {
        var received: [Int] = []
        let finished = AsyncStream<Void>.makeStream()
        let updates = SDKUpdates<Int> { value in
            await Task.yield()
            received.append(value)
            if value == 63 { finished.continuation.finish() }
        }
        defer { updates.stop() }
        let send = updates.send
        await Task.detached {
            for value in 0..<64 { send(value) }
        }.value
        try await wait(finished.stream)
        #expect(received == Array(0..<64))
    }

    @Test("a late initial block list cannot undo newer snapshots")
    func staleSnapshot() async throws {
        var received: [[String]] = []
        let started = AsyncStream<Void>.makeStream()
        let resume = AsyncStream<Void>.makeStream()
        let delivered = AsyncStream<Void>.makeStream()
        let updates = SDKUpdates<[String]>(latestOnly: true, initial: {
            started.continuation.finish()
            // Simulate an SDK call which returns an obsolete result despite cancellation.
            await Task.detached { for await _ in resume.stream {} }.value
            return ["old"]
        }, receive: { ids in
            received.append(ids)
            if ids == ["one", "two"] { delivered.continuation.finish() }
        })
        defer {
            resume.continuation.finish()
            updates.stop()
        }
        try await wait(started.stream)
        updates.send(["one"])
        updates.send(["one", "two"])
        try await wait(delivered.stream)
        resume.continuation.finish()
        try await withTimeout(.seconds(5)) { await updates.initialRead?.value }
        // A waiting consumer can already have picked up "one" when the second value arrives.
        // The stale initial answer must never be shown, even briefly.
        #expect(received.last == ["one", "two"])
        #expect(!received.contains(["old"]))
        #expect(received.count <= 2)
    }

    @Test("an initial list is displayed when there is no newer callback")
    func initialSnapshot() async throws {
        var received: [[String]] = []
        let updates = SDKUpdates<[String]>(latestOnly: true, initial: { ["one"] }, receive: {
            received.append($0)
        })
        defer { updates.stop() }
        try await withTimeout(.seconds(5)) { await updates.initialRead?.value }
        #expect(received == [["one"]])
    }

    @Test("ending the session discards pending and late callbacks")
    func stop() async throws {
        var received: [Int] = []
        let updates = SDKUpdates<Int> { received.append($0) }
        let callback = updates.send
        callback(1)
        updates.stop()
        callback(2)
        try await withTimeout(.seconds(5)) { await updates.reader.value }
        #expect(received.isEmpty)
    }
}
