import Foundation

/// One consumer per SDK listener. Starting a Task for each callback lets the main actor see a
/// cancellation before the request it belongs to. Only complete snapshots may replace one another.
@MainActor
final class SDKUpdates<Value: Sendable> {
    let send: @Sendable (Value) -> Void
    private let continuation: AsyncStream<Value>.Continuation
    // Callers can join these tasks when necessary. Signing out must never wait for the SDK.
    let reader: Task<Void, Never>
    let initialRead: Task<Void, Never>?

    init(latestOnly: Bool = false,
         initial: (@Sendable () async -> Value?)? = nil,
         receive: @escaping @MainActor @Sendable (Value) async -> Void) {
        let (values, continuation) = AsyncStream<Value>.makeStream(
            bufferingPolicy: latestOnly ? .bufferingNewest(1) : .unbounded
        )
        self.continuation = continuation
        send = { continuation.yield($0) }

        // A live update supersedes a still-pending initial read, even if the SDK ignores
        // cancellation and returns an obsolete snapshot later.
        let first = initial.map { read in
            Task { @MainActor in
                guard !Task.isCancelled, let value = await read(), !Task.isCancelled else { return }
                await receive(value)
            }
        }
        initialRead = first
        reader = Task { @MainActor in
            for await value in values {
                guard !Task.isCancelled else { return }
                first?.cancel()
                await receive(value)
            }
        }
    }

    func stop() {
        initialRead?.cancel()
        reader.cancel()
        continuation.finish()
    }

    deinit {
        initialRead?.cancel()
        reader.cancel()
        continuation.finish()
    }
}
