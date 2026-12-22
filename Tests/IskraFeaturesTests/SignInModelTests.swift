import Testing
import Foundation
@testable import IskraCore
@testable import IskraFeatures

extension Tag {
    @Tag static var network: Self
}

/// Drives the sign-in screen's model directly — the same object the "Continue" button
/// calls, with the same arguments. Everything between the tap and the homeserver is
/// under test here; only the literal SwiftUI button press is not.
@MainActor
@Suite
struct SignInModelTests {
    private let root = URL.temporaryDirectory.appending(component: "IskraSignInModel-\(UUID())")

    private func model(loopback: Bool = false) -> SignInModel {
        let authentication = AuthenticationService(
            environment: AppEnvironment(storage: .scratch(root)),
            sessionStore: SessionStore(secrets: InMemorySecrets()),
            fixedRoute: loopback ? .init(proxy: nil, rootCertificates: []) : nil
        )
        let model = SignInModel(authentication: authentication) { _ in
            Issue.record("Nothing here should reach a signed-in session")
        }
        model.begin(.signIn)
        return model
    }

    @Test("typing a real server and continuing offers a way in", .tags(.network),
          .enabled(if: ProcessInfo.processInfo.environment["ISKRA_LIVE_DISCOVERY"] == "1",
                   "Set ISKRA_LIVE_DISCOVERY=1 to contact matrix.org"))
    func findsRealServer() async {
        defer { try? FileManager.default.removeItem(at: root) }
        let model = model()
        model.address = "matrix.org"

        #expect(model.canContinue)

        await model.findServer()

        #expect(model.problem == nil)
        switch model.step {
        case let .methods(options), let .credentials(options, .signIn):
            #expect(options.canUseSingleSignOn || options.supportsPassword)
        default:
            Issue.record("Expected to reach the sign-in step, got \(model.step)")
        }
        await model.back()
    }

    @Test("a typo produces a sentence the user can act on", .tags(.network),
          .enabled(if: ProcessInfo.processInfo.environment["ISKRA_LIVE_DISCOVERY"] == "1",
                   "Set ISKRA_LIVE_DISCOVERY=1 to exercise DNS resolution"))
    func explainsBadAddress() async throws {
        try await checkBadAddress("definitely-not-a-homeserver.invalid", loopback: false)
    }

    private struct NotAHomeserver: HTTPUpstream {
        func send(_ request: ProxiedRequest) async throws -> ProxiedResponse {
            ProxiedResponse(status: 404)
        }
    }

    @Test("a local server without Matrix produces the address error without public DNS")
    func explainsNonHomeserver() async throws {
        let proxy = LocalHTTPProxy(upstream: NotAHomeserver())
        let port = try await proxy.start()
        defer { Task { await proxy.stop() } }
        try await checkBadAddress("http://127.0.0.1:\(port)", loopback: true)
    }

    private func checkBadAddress(_ address: String, loopback: Bool) async throws {
        defer { try? FileManager.default.removeItem(at: root) }
        let model = model(loopback: loopback)
        model.address = address

        await model.findServer()

        #expect(model.step == .enteringAddress(.signIn))

        let problem = try #require(model.problem.map { String(localized: $0) })
        // The message must be about the address, because that is what is wrong and
        // what the user can fix.
        #expect(problem.contains("address"))
        // And it must not leak protocol vocabulary onto the screen.
        #expect(!problem.lowercased().contains("homeserver"))
        #expect(model.bridgeEnabled == TunnelSettings.asksForBridge())
    }

    /// The field starts empty — no server is chosen for anybody — and an empty one, or one of
    /// spaces, cannot be submitted.
    @Test("the server starts empty, and an empty one cannot be submitted")
    func requiresAnAddress() {
        let model = model()
        #expect(model.address.isEmpty)
        #expect(!model.canContinue)

        model.address = "  "
        #expect(!model.canContinue)
    }

    @Test("the server is shown without its scheme or a trailing slash")
    func serverName() {
        let model = model()
        model.address = "https://example.org/"
        #expect(model.serverName == "example.org")
    }
}
