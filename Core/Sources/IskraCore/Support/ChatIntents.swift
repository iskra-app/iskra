import Foundation

/// Shortcuts can ask for suggestions without the app on screen, then run a saved choice much
/// later. Check the lock at both points and resolve the account again immediately before use.
public enum ChatIntents {
    enum Failure: LocalizedError, Equatable {
        case locked
        case unavailable

        var errorDescription: String? {
            switch self {
            case .locked: String(localized: CoreStrings.Share.locked)
            case .unavailable: String(localized: CoreStrings.Share.chatUnavailable)
            }
        }
    }

    public static func isLocked(in defaults: UserDefaults? = ChatDirectory.sharedDefaults) -> Bool {
        guard let defaults else { return true }
        return AppLock.isLockedNow(defaults: defaults)
    }

    public static func entries(in defaults: UserDefaults? = ChatDirectory.sharedDefaults) -> [ChatDirectoryEntry] {
        guard !isLocked(in: defaults) else { return [] }
        return ChatDirectory.directory(from: defaults).filter { $0.accountID != nil }
    }

    /// A shortcut saved before there were accounts holds a bare room ID. It only has an
    /// unambiguous sender when exactly one current account lists that room.
    public static func resolve(_ id: String, in entries: [ChatDirectoryEntry]) -> ChatDirectoryEntry? {
        let matches = entries.filter { $0.entityID == id || $0.id == id }
        guard matches.count == 1, let entry = matches.first, entry.accountID != nil else { return nil }
        return entry
    }

    @MainActor
    public static func perform(id: String, message: String? = nil) async throws {
        try await perform(id: id, message: message, in: ChatDirectory.sharedDefaults) {
            // Authenticate just this action. Do not extend the app's grace period for pushes.
            let reason = message == nil ? CoreStrings.Share.openReason : CoreStrings.Share.unlockReason
            return await AppLock().authenticate(reason: String(localized: reason))
        }
    }

    @MainActor
    static func perform(id: String, message: String?, in defaults: UserDefaults?,
                        authenticate: () async -> Bool) async throws {
        guard let defaults else { throw Failure.locked }
        if isLocked(in: defaults) {
            guard await authenticate() else { throw Failure.locked }
        }
        // The account could have left while the system was asking for authentication.
        guard let entry = resolve(id, in: ChatDirectory.directory(from: defaults)) else {
            throw Failure.unavailable
        }
        if let message {
            ChatDirectory.enqueue(.init(roomID: entry.id, text: message, accountID: entry.accountID), in: defaults)
        }
        ChatDirectory.requestOpen(roomID: entry.id, accountID: entry.accountID, in: defaults)
    }
}
