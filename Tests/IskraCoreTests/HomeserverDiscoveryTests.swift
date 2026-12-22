import Testing
import Foundation
@testable import IskraCore

/// Contacts matrix.org and example.com. The network tag alone does not stop Swift Testing
/// from running these in the default suite. Opt in with
/// ISKRA_LIVE_DISCOVERY=1 swift test --filter 'HomeserverDiscoveryTests|SignInModelTests'
///
/// This is the test that proves the lower half of the app is wired up: it builds a
/// `Client` across the FFI, creates an encrypted store on disk, performs well-known
/// discovery, and reads back how the server lets people in. If sign-in breaks, it
/// breaks here first.
@Suite(.tags(.network), .enabled(if: ProcessInfo.processInfo.environment["ISKRA_LIVE_DISCOVERY"] == "1",
                                "Set ISKRA_LIVE_DISCOVERY=1 to contact public servers"))
struct HomeserverDiscoveryTests {
    private let root = URL.temporaryDirectory.appending(component: "IskraDiscovery-\(UUID())")

    private func service() -> AuthenticationService {
        AuthenticationService(environment: AppEnvironment(storage: .scratch(root)),
                              sessionStore: SessionStore(secrets: InMemorySecrets()))
    }

    @Test("matrix.org is found and offers a way to sign in")
    func discoversMatrixOrg() async throws {
        defer { try? FileManager.default.removeItem(at: root) }
        let service = service()

        let options = try await service.startSignIn(homeserverAddress: "matrix.org")

        // Whatever it offers, it must offer something, or nobody could sign in at all.
        #expect(options.canUseSingleSignOn || options.supportsPassword)
        #expect(options.resolvedHomeserverURL.contains("matrix.org"))

        await service.cancelSignIn()
    }

    @Test("a domain that is not a homeserver is reported as not found")
    func rejectsNonHomeserver() async throws {
        defer { try? FileManager.default.removeItem(at: root) }
        let service = service()

        do {
            _ = try await service.startSignIn(homeserverAddress: "example.com")
            Issue.record("example.com is not a homeserver, so this should have thrown")
        } catch AuthenticationError.homeserverNotFound {
            // Correct: and specifically *this* error, not a storage failure wearing
            // its clothes.
        }
    }
}

extension Tag {
    @Tag static var network: Self
}
