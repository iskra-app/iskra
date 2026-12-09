#if ISKRA_X_STANDALONE
import Foundation
import Security

/// Storage configuration for the separately signed Iskra X app. Keychain
/// supplies the current bundle's private access group when none is specified.
enum AppEnvironment {
    static let accountService = "wtf.iskra.x.standalone.accounts"
    static let iskraXAccountKeychain = Keychain(service: accountService)
    static var iskraXAppearanceDirectory: URL {
        URL.applicationSupportDirectory.appending(component: "Iskra-X-Appearance", directoryHint: .isDirectory)
    }
    #if DEBUG
    static let iskraXFixtureKeychain = Keychain(service: "wtf.iskra.x.standalone.fixture")
    #endif
}

#if DEBUG
enum IskraXStandaloneStorageProbe {
    enum Failure: Error {
        case bundleIdentifier
        case sandbox
        case fileRoundTrip
        case keychainRoundTrip
        case accessGroup
    }

    /// Run in the signed app. Both round-trips use disposable probe data.
    static func run() throws {
        let bundleID = "wtf.iskra.x"
        guard Bundle.main.bundleIdentifier == bundleID else { throw Failure.bundleIdentifier }
        try checkSandbox()
        try checkKeychain(bundleID: bundleID)
    }

    private static func checkSandbox() throws {
        let root = URL.applicationSupportDirectory.resolvingSymlinksInPath()
        let home = URL(fileURLWithPath: NSHomeDirectory(), isDirectory: true).resolvingSymlinksInPath()
        guard root.pathComponents.starts(with: home.pathComponents) else { throw Failure.sandbox }

        let folder = root.appending(component: "Iskra-X-Storage-Probe-" + UUID().uuidString,
                                   directoryHint: .isDirectory)
        let manager = FileManager.default
        try manager.createDirectory(at: folder, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        defer { try? manager.removeItem(at: folder) }
        let file = folder.appending(component: "probe")
        let expected = Data([0x49, 0x58])
        try expected.write(to: file, options: .atomic)
        guard try Data(contentsOf: file) == expected else { throw Failure.fileRoundTrip }
    }

    private static func checkKeychain(bundleID: String) throws {
        let account = "storage-probe-" + UUID().uuidString
        let expected = Data(repeating: 0xa7, count: 32)
        let keychain = AppEnvironment.iskraXAccountKeychain
        defer { try? keychain.removeItem(for: account) }
        try keychain.set(expected, for: account)
        guard try keychain.data(for: account) == expected else { throw Failure.keychainRoundTrip }

        let query: [CFString: Any] = [
            kSecClass: kSecClassGenericPassword,
            kSecAttrService: AppEnvironment.accountService,
            kSecAttrAccount: account,
            kSecUseDataProtectionKeychain: true,
            kSecReturnAttributes: true,
            kSecMatchLimit: kSecMatchLimitOne
        ]
        var result: CFTypeRef?
        guard SecItemCopyMatching(query as CFDictionary, &result) == errSecSuccess,
              let attributes = result as? [String: Any],
              let accessGroup = attributes[kSecAttrAccessGroup as String] as? String else {
            throw Failure.accessGroup
        }
        let suffix = "." + bundleID
        let teamPrefix = accessGroup.hasSuffix(suffix) ? accessGroup.dropLast(suffix.count) : ""
        guard accessGroup == bundleID || (teamPrefix.count == 10 && teamPrefix.utf8.allSatisfy({
            (48...57).contains($0) || (65...90).contains($0)
        })) else { throw Failure.accessGroup }
    }
}
#endif
#endif
