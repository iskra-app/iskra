import Foundation

private final class EmptySecretStore: SecretStore {
    func hasSecretForLabel(label: String) -> Bool { false }
    func hasSecretForAccountId(accountIdHex: String) -> Bool { false }

    func writeSecret(label: String, accountIdHex: String, secretKeyHex: String) throws {
        throw SmokeFailure.unexpectedCredentialWrite
    }

    func loadSecret(label: String, accountIdHex: String) throws -> String {
        throw MarmotKitError.SecretNotFound(details: "Empty smoke-test root")
    }

    func removeSecret(label: String, accountIdHex: String) throws {
        throw SmokeFailure.unexpectedCredentialWrite
    }
}

private enum SmokeFailure: Error {
    case unexpectedCredentialWrite
    case unexpectedAccounts
    case runtimeAcceptedSecondOwner
}

@main
struct AppleSmoke {
    static func main() async throws {
        let files = FileManager.default
        let parent = files.temporaryDirectory.resolvingSymlinksInPath()
        let root = parent.appendingPathComponent("iskra-mdk-smoke-\(UUID().uuidString)")
        try files.createDirectory(at: root, withIntermediateDirectories: false,
                                  attributes: [.posixPermissions: 0o700])
        defer { try? files.removeItem(at: root) }

        let first = try open(root)
        try requireEmpty(first)
        do {
            let second = try open(root)
            try await second.shutdownAndClose()
            throw SmokeFailure.runtimeAcceptedSecondOwner
        } catch MarmotKitError.RuntimeBusy {
            print("Swift/MDK: second owner received RuntimeBusy")
        }

        try await first.shutdownAndClose()
        let reopened = try open(root)
        try requireEmpty(reopened)
        try await reopened.shutdownAndClose()
        print("Swift/MDK: same root reopened after shutdownAndClose")
    }

    private static func open(_ root: URL) throws -> Marmot {
        try Marmot.newWithConfiguration(
            rootPath: root.path,
            relayUrls: ["ws://127.0.0.1:9"],
            options: MarmotOptions(relayPolicy: .allowLoopback, secretStore: EmptySecretStore(),
                                   deployment: marmotDeploymentNeutral())
        )
    }

    private static func requireEmpty(_ kit: Marmot) throws {
        guard try kit.listAccounts().isEmpty else { throw SmokeFailure.unexpectedAccounts }
    }
}
