import Foundation
import Synchronization

/// The operation did not answer inside its limit.
public struct TimeoutError: Error, Equatable {
    public let limit: Duration
}

/// Who won the race. A `Mutex` guards it so that exactly one of them does.
private struct TimeoutState<Value: Sendable> {
    var continuation: CheckedContinuation<Value, any Error>?
    var work: Task<Void, Never>?
    var settled = false

    /// A result that arrived before there was anybody to give it to.
    ///
    /// This exists because of a hang, and the hang was in the one situation this whole file is
    /// supposed to cover. `withTaskCancellationHandler` runs `onCancel` **immediately** when the
    /// surrounding task is *already* cancelled — before the body has run, and therefore before
    /// `continuation` has been installed. The cancellation would take the lock, mark the race
    /// settled, find no continuation, and resume nothing; the operation and the timer would then
    /// both stand down on `guard !settled`; and the caller would wait forever.
    ///
    /// That is not a corner. It is a notification extension at `serviceExtensionTimeWillExpire`,
    /// and a SwiftUI `.task` the instant its view goes away. So a result with no continuation to
    /// go to is *kept* here, and handed over the moment one appears. `TimeoutTests` pins it.
    var pending: Result<Value, any Error>?
}

/// Runs `operation`, and gives up on it after `limit`.
///
/// The loser is cancelled but deliberately **not awaited**. That is the whole point:
/// this exists to bound a call that might never come back, so it cannot be built on the
/// assumption that the call notices it has been cancelled. A `withThrowingTaskGroup`
/// would read more idiomatically and would quietly do nothing here — a group waits for
/// its children before it returns, so an operation that ignores cancellation would still
/// hold the caller forever, which is the exact bug this is here to prevent.
///
/// The timer task outlives a fast success by up to `limit`. It is a sleeping task that
/// resumes nothing, and racing to cancel it would cost more than it saves.
public func withTimeout<T: Sendable>(
    _ limit: Duration,
    operation: @escaping @Sendable () async throws -> T
) async throws -> T {
    let state = Mutex(TimeoutState<T>())

    // Whoever gets here first owns the result; everyone after is ignored, so the
    // continuation is resumed exactly once.
    let settle: @Sendable (Result<T, any Error>) -> Void = { result in
        let continuation = state.withLock { state -> CheckedContinuation<T, any Error>? in
            guard !state.settled else { return nil }
            state.settled = true

            // Nobody to hand it to yet — an already-cancelled caller settles before the body
            // has even run. Keep it; the body picks it up as soon as it has a continuation.
            guard let continuation = state.continuation else {
                state.pending = result
                return nil
            }
            return continuation
        }
        continuation?.resume(with: result)
    }

    let abandonWork: @Sendable () -> Void = {
        state.withLock { $0.work }?.cancel()
    }

    return try await withTaskCancellationHandler {
        try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<T, any Error>) in
            // Attached before the work starts, and in that order: a fast operation could
            // otherwise finish and settle into a continuation that is not there yet, and
            // the caller would wait forever — the very bug this is fixing.
            //
            // And the race can already have been won before we got here at all, by a caller who
            // was cancelled before the body ran. In that case the answer is waiting in `pending`
            // and there is nothing left to start: resume with it and do not launch the work or
            // the timer, which would be a network call made on behalf of somebody who has gone.
            let pending = state.withLock { race -> Result<T, any Error>? in
                if let pending = race.pending { return pending }
                race.continuation = continuation
                // Publish both handles together. A cancellation between installing the
                // continuation and recording the task used to leave live work behind.
                race.work = Task {
                    do {
                        try Task.checkCancellation()
                        settle(.success(try await operation()))
                    } catch {
                        settle(.failure(error))
                    }
                }
                return nil
            }

            if let pending {
                continuation.resume(with: pending)
                return
            }

            Task {
                try? await Task.sleep(for: limit)
                settle(.failure(TimeoutError(limit: limit)))
                abandonWork()
            }
        }
    } onCancel: {
        settle(.failure(CancellationError()))
        abandonWork()
    }
}
