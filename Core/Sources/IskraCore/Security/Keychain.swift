import Foundation
import Security

public enum KeychainError: Error, Equatable {
    case unexpectedStatus(OSStatus)
    case dataCorrupted
}

/// A thin, deliberately boring wrapper over the data-protection Keychain.
///
/// Three choices here are load-bearing and should not be "simplified" later:
///
/// 1. `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly` — the notification
///    extension has to decrypt messages that arrive while the phone is locked, so
///    the secrets must be readable after first unlock. `ThisDeviceOnly` then makes
///    sure they are never carried off the device in an iCloud Keychain sync or an
///    unencrypted backup.
///
/// 2. `kSecUseDataProtectionKeychain` — on macOS this opts us into the same
///    keychain semantics as iOS. Without it, access groups and accessibility
///    attributes quietly do nothing on the Mac.
///
/// 3. `kSecAttrAccessGroup` — how the app and its extensions see the same items. It
///    is optional: with no access group the items live in the app's own keychain,
///    which is all a standalone build needs and requires no provisioning.
public struct Keychain: Sendable {
    private let service: String
    private let accessGroup: String?

    public init(service: String = "wtf.iskra.session", accessGroup: String? = nil) {
        self.service = service
        self.accessGroup = accessGroup
    }

    private func baseQuery(for key: String) -> [CFString: Any] {
        var query: [CFString: Any] = [
            kSecClass: kSecClassGenericPassword,
            kSecAttrService: service,
            kSecAttrAccount: key,
            kSecUseDataProtectionKeychain: true
        ]
        if let accessGroup {
            query[kSecAttrAccessGroup] = accessGroup
        }
        return query
    }

    private func attributes(for data: Data) -> [CFString: Any] {
        [
            kSecValueData: data,
            kSecAttrAccessible: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        ]
    }

    /// A late refresh from the notification extension must never add a deleted item.
    public func replaceIfPresent(_ data: Data, for key: String) throws -> Bool {
        let status = SecItemUpdate(baseQuery(for: key) as CFDictionary, attributes(for: data) as CFDictionary)
        switch status {
        case errSecSuccess: return true
        case errSecItemNotFound: return false
        default: throw KeychainError.unexpectedStatus(status)
        }
    }

    public func set(_ data: Data, for key: String) throws {
        if try replaceIfPresent(data, for: key) { return }
        guard try insertIfMissing(data, for: key) else {
            throw KeychainError.unexpectedStatus(errSecDuplicateItem)
        }
    }

    /// SecItemAdd arbitrates first use across the app and its notification extension.
    public func insertIfMissing(_ data: Data, for key: String) throws -> Bool {
        var query = baseQuery(for: key)
        query.merge(attributes(for: data)) { current, _ in current }
        let addStatus = SecItemAdd(query as CFDictionary, nil)
        switch addStatus {
        case errSecSuccess: return true
        case errSecDuplicateItem: return false
        default: throw KeychainError.unexpectedStatus(addStatus)
        }
    }

    public func data(for key: String) throws -> Data? {
        var query = baseQuery(for: key)
        query[kSecReturnData] = true
        query[kSecMatchLimit] = kSecMatchLimitOne

        var result: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &result)

        switch status {
        case errSecSuccess:
            guard let data = result as? Data else { throw KeychainError.dataCorrupted }
            return data
        case errSecItemNotFound:
            return nil
        default:
            throw KeychainError.unexpectedStatus(status)
        }
    }

    public func removeItem(for key: String) throws {
        let status = SecItemDelete(baseQuery(for: key) as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else {
            throw KeychainError.unexpectedStatus(status)
        }
    }

    /// Used when signing out. Everything we hold is per-session, so it all goes.
    public func removeAll() throws {
        var query: [CFString: Any] = [
            kSecClass: kSecClassGenericPassword,
            kSecAttrService: service,
            kSecUseDataProtectionKeychain: true
        ]
        if let accessGroup {
            query[kSecAttrAccessGroup] = accessGroup
        }
        let status = SecItemDelete(query as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else {
            throw KeychainError.unexpectedStatus(status)
        }
    }
}
