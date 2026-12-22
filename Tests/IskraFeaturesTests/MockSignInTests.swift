import Foundation
import Testing
@testable import IskraCore
@testable import IskraFeatures

/// The sign-in screen's model against `SignInMockServer` — the same object the buttons call, with
/// no network at all. The network-tagged `SignInModelTests` prove the same model against
/// matrix.org; these prove it against a server whose answers are known, which is what lets them
/// check the failures as well as the success.
@MainActor
@Suite("Sign-in against the mock server", .serialized)
struct MockSignInTests {
    private func authentication(onSessionRemoved: @escaping @MainActor @Sendable (String) -> Void = { _ in }) -> AuthenticationService {
        AuthenticationService(environment: AppEnvironment(storage: .scratch(URL.temporaryDirectory.appending(component: "IskraMockTests-\(UUID())"))),
                              sessionStore: SessionStore(secrets: InMemorySecrets()),
                              onSessionRemoved: onSessionRemoved)
    }

    @Test("choose an intent before discovery, then change it without losing the address")
    func welcome() async {
        let model = SignInModel(authentication: authentication(), address: "example.org") { _ in }
        #expect(model.step == .welcome)
        #expect(!model.canContinue)
        model.begin(.createAccount)
        #expect(model.step == .enteringAddress(.createAccount))
        await model.back()
        #expect(model.step == .welcome)
        model.begin(.signIn)
        #expect(model.step == .enteringAddress(.signIn))
        #expect(model.address == "example.org")
    }

    @Test("the password option is available before opening the browser")
    func findsServer() async throws {
        let server = SignInMockServer()
        let (proxy, address) = try await server.start()
        defer { Task { await proxy.stop() } }
        let model = SignInModel(authentication: authentication(), address: address) { _ in }
        model.begin(.signIn)
        await model.findServer()
        guard case let .methods(options) = model.step else {
            Issue.record("expected the sign-in methods, got \(model.step)")
            return
        }
        #expect(options.supportsPassword)
        model.usePassword()
        #expect(model.step == .credentials(options, .signIn))
        model.password = "unused"
        await model.back()
        #expect(model.password.isEmpty)
        #expect(model.step == .methods(options))
        await model.back()
        #expect(model.step == .enteringAddress(.signIn))
        #expect(model.address == address)
    }

    @Test("password-only servers go straight to the form")
    func signInOpensFormAndBack() async throws {
        let server = SignInMockServer(configuration: .init(offersOAuth: false, offersRegistration: false))
        let (proxy, address) = try await server.start()
        defer { Task { await proxy.stop() } }
        let model = SignInModel(authentication: authentication(), address: address) { _ in }
        model.begin(.signIn)
        await model.findServer()
        guard case .credentials(_, .signIn) = model.step else {
            Issue.record("expected the form, got \(model.step)")
            return
        }
        await model.back()
        #expect(model.step == .enteringAddress(.signIn))
    }

    @Test("a closed OAuth server never falls through to password registration")
    func noRegistrationStays() async throws {
        let server = SignInMockServer(configuration: .init(offersRegistration: false))
        let (proxy, address) = try await server.start()
        defer { Task { await proxy.stop() } }
        let model = SignInModel(authentication: authentication(), address: address) { _ in }
        model.begin(.createAccount)
        await model.findServer()
        #expect(model.problem == Strings.SignIn.Problem.noRegistration)
        #expect(model.step == .enteringAddress(.createAccount))
    }

    @Test("a legacy registration creates one account and signs in with the SDK")
    func registersWithPassword() async throws {
        let server = SignInMockServer(configuration: .init(offersOAuth: false))
        let (proxy, address) = try await server.start()
        defer { Task { await proxy.stop() } }
        var signedIn: UserSession?
        let model = SignInModel(authentication: authentication(), address: address) { signedIn = $0 }
        model.begin(.createAccount)
        await model.findServer()
        guard case .credentials(_, .createAccount) = model.step else {
            Issue.record("expected the registration form, got \(model.step)")
            return
        }
        #expect(server.requests.allSatisfy { !$0.target.hasSuffix("/register") })
        model.username = "alice"
        model.password = "new-password"
        await model.submitCredentials()
        #expect(model.problem == Strings.SignIn.Problem.nameTaken)
        model.username = "newuser"
        model.password = "new-password"
        await model.submitCredentials()
        #expect(model.problem == nil)
        #expect(model.password.isEmpty)
        #expect(signedIn?.userID == "@newuser:iskra.test")
        await signedIn?.signOut()
    }

    @Test("a password signs in and hands the session up")
    func passwordSignsIn() async throws {
        let server = SignInMockServer()
        let (proxy, address) = try await server.start()
        defer { Task { await proxy.stop() } }

        var signedIn: UserSession?
        let model = SignInModel(authentication: authentication(), address: address) { signedIn = $0 }
        model.begin(.signIn)
        await model.findServer()
        model.usePassword()
        model.username = "alice"
        model.password = "password"
        await model.submitCredentials()

        #expect(model.problem == nil)
        #expect(model.password.isEmpty)
        #expect(signedIn?.userID == "@alice:iskra.test")
    }

    @Test("a wrong password says so and keeps the user on the screen")
    func wrongPassword() async throws {
        let server = SignInMockServer()
        let (proxy, address) = try await server.start()
        defer { Task { await proxy.stop() } }

        let model = SignInModel(authentication: authentication(), address: address) { _ in
            Issue.record("a wrong password must not sign anybody in")
        }
        model.begin(.signIn)
        await model.findServer()
        model.usePassword()
        model.username = "alice"
        model.password = "nope"
        await model.submitCredentials()

        #expect(model.problem == Strings.SignIn.Problem.badCredentials)
        #expect(!model.isBusy)
    }

    @Test("a new account gets as far as its recovery code")
    func newAccountSetsUp() async throws {
        let server = SignInMockServer()
        let (proxy, address) = try await server.start()
        defer { Task { await proxy.stop() } }

        var signedIn: UserSession?
        let model = SignInModel(authentication: authentication(), address: address) { signedIn = $0 }
        model.begin(.signIn)
        await model.findServer()
        model.usePassword()
        model.username = "alice"
        model.password = "password"
        await model.submitCredentials()
        let session = try #require(signedIn)

        // What the root view does next: start the session, and ask where the account stands.
        try await session.start()
        let setup = RecoverySetupModel(session: session)
        await setup.begin()

        #expect(setup.step == .code, "the first-run screen should show a fresh recovery code")
        #expect(setup.code != nil)

        // And nothing along the way was met with a shrug. An SDK update that starts asking for
        // something new fails here, by name, rather than as a first-run screen that quietly gives up.
        let unanswered = server.unanswered.map { "\($0.method) \($0.target)" }
        #expect(unanswered.isEmpty, "the mock server had no answer for: \(unanswered)")
        await session.signOut()
    }

    @Test("the launch words pick the kind of server")
    func launchWords() {
        let plain = MockSignIn.configuration(from: ["Iskra", "--mock-signin"])
        #expect(plain.offersOAuth && plain.offersRegistration && plain.offersPassword)

        let password = MockSignIn.configuration(from: ["Iskra", "--mock-signin", "password"])
        #expect(!password.offersOAuth && !password.offersRegistration && password.offersPassword)

        let sso = MockSignIn.configuration(from: ["Iskra", "--mock-signin", "sso", "slow"])
        #expect(sso.offersLegacySSO && !sso.offersPassword && !sso.offersOAuth)
        #expect(sso.latency == .seconds(2))

        let closed = MockSignIn.configuration(from: ["Iskra", "--mock-signin", "closed"])
        #expect(closed.offersOAuth && !closed.offersRegistration)
    }

    // MARK: - More than one account

    /// Signs in with a password through the model, the way the sheet does.
    private func signIn(_ username: String,
                        with authentication: AuthenticationService,
                        at address: String) async -> (UserSession?, SignInModel) {
        var signedIn: UserSession?
        let model = SignInModel(authentication: authentication, address: address) { signedIn = $0 }
        model.begin(.signIn)
        await model.findServer()
        model.usePassword()
        model.username = username
        model.password = "password"
        await model.submitCredentials()
        return (signedIn, model)
    }

    @Test("a second account is added beside the first, and the first stays signed in")
    func twoAccounts() async throws {
        let server = SignInMockServer(configuration: .init(accounts: ["alice": "password", "bob": "password"]))
        let (proxy, address) = try await server.start()
        defer { Task { await proxy.stop() } }

        var removed: [String] = []
        let authentication = authentication { removed.append($0) }
        let (alice, _) = await signIn("alice", with: authentication, at: address)
        let aliceSession = try #require(alice)
        await authentication.sessionOpened(aliceSession.sessionID)

        let (bob, _) = await signIn("bob", with: authentication, at: address)
        let bobSession = try #require(bob)

        #expect(authentication.accounts().map(\.userID) == ["@alice:iskra.test", "@bob:iskra.test"])
        #expect(authentication.activeAccountID() == bobSession.sessionID)
        #expect(aliceSession.sessionID != bobSession.sessionID)
        #expect(removed.isEmpty)

        // Signing out of one leaves the other exactly where it was.
        await bobSession.signOut()
        #expect(removed == [bobSession.sessionID])
        #expect(authentication.accounts().map(\.userID) == ["@alice:iskra.test"])
        #expect(authentication.activeAccountID() == aliceSession.sessionID)
    }

    @Test("adding the account that is open is refused, and says why")
    func theOpenAccountCannotBeAddedAgain() async throws {
        let server = SignInMockServer()
        let (proxy, address) = try await server.start()
        defer { Task { await proxy.stop() } }

        var removed: [String] = []
        let authentication = authentication { removed.append($0) }
        let (alice, _) = await signIn("alice", with: authentication, at: address)
        await authentication.sessionOpened(try #require(alice).sessionID)

        let (again, model) = await signIn("alice", with: authentication, at: address)

        #expect(again == nil)
        #expect(model.problem == Strings.SignIn.Problem.alreadySignedIn)
        #expect(model.step == .enteringAddress(.signIn))
        #expect(authentication.accounts().count == 1)
        #expect(removed.isEmpty)
    }

    /// An account that could not be opened — its session ended, its store would not decrypt — is
    /// mended by signing in again, and the broken record makes way rather than refusing it.
    @Test("signing in again to an account that is not open replaces its old record")
    func aClosedAccountIsReplaced() async throws {
        let server = SignInMockServer()
        let (proxy, address) = try await server.start()
        defer { Task { await proxy.stop() } }

        var removed: [String] = []
        let authentication = authentication { removed.append($0) }
        let (first, _) = await signIn("alice", with: authentication, at: address)
        let old = try #require(first).sessionID

        let (second, _) = await signIn("alice", with: authentication, at: address)
        let new = try #require(second).sessionID

        #expect(old != new)
        #expect(authentication.accounts().map(\.sessionID) == [new])
        #expect(removed == [old])
    }

    @Test("revocation before the account opens also clears its shared data")
    func revokedDuringRestore() async throws {
        let server = SignInMockServer(configuration: .init(accounts: ["alice": "password", "bob": "password"]))
        let (proxy, address) = try await server.start()
        defer { Task { await proxy.stop() } }

        let suite = "iskra.removal.\(UUID())"
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let authentication = authentication { id in
            ChatDirectory.forget(account: id, in: defaults, faces: nil)
            UnreadCounts.forget(account: id, in: defaults)
        }
        let (alice, _) = await signIn("alice", with: authentication, at: address)
        let (bob, _) = await signIn("bob", with: authentication, at: address)
        let first = try #require(alice).sessionID
        let second = try #require(bob).sessionID
        for id in [first, second] {
            ChatDirectory.writeDirectory([ChatDirectoryEntry(id: "!room", name: "Chat", accountID: id)],
                                         account: id, to: defaults)
            ChatDirectory.enqueue(.init(roomID: "!room", text: "pending", accountID: id), in: defaults)
            UnreadCounts.set(3, forAccount: id, in: defaults)
        }
        await authentication.forgetSession(first)
        #expect(authentication.accounts().map(\.sessionID) == [second])
        #expect(ChatDirectory.directory(from: defaults).compactMap(\.accountID) == [second])
        #expect(ChatDirectory.accountsWaitingToSend(in: defaults) == [second])
        #expect(UnreadCounts.all(in: defaults) == [second: 3])
    }
}
