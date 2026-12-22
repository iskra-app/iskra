import Foundation
import Testing

@testable import IskraCore

/// Plays the browser: loads a URL and hands back where it was redirected, without following it.
/// The redirect is to `wtf.iskra:`, which nothing here could follow anyway — in the app
/// that is the moment `ASWebAuthenticationSession` catches it.
private final class Browser: NSObject, URLSessionTaskDelegate {
    func urlSession(_ session: URLSession, task: URLSessionTask,
                    willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest) async -> URLRequest? { nil }

    /// Fills in the page's form the way a person would and presses its button.
    func submit(_ page: URL, username: String, password: String) async throws -> (status: Int, location: URL?, body: String) { // swiftlint:disable:this large_tuple
        let session = URLSession(configuration: .ephemeral, delegate: self, delegateQueue: nil)

        let (html, _) = try await session.data(from: page)
        let fields = Self.hiddenFields(in: String(bytes: html, encoding: .utf8) ?? "")

        var approve = try #require(URLComponents(url: page, resolvingAgainstBaseURL: false))
        approve.path = "/_mock/oauth/approve"
        approve.queryItems = fields.map { URLQueryItem(name: $0.key, value: $0.value) }
            + [URLQueryItem(name: "username", value: username), URLQueryItem(name: "password", value: password)]

        let (data, response) = try await session.data(from: try #require(approve.url))
        let http = try #require(response as? HTTPURLResponse)
        let location = (http.value(forHTTPHeaderField: "Location")).flatMap(URL.init(string:))
        return (http.statusCode, location, String(bytes: data, encoding: .utf8) ?? "")
    }

    private static func hiddenFields(in html: String) -> [String: String] {
        let pattern = #/<input type="hidden" name="([^"]*)" value="([^"]*)">/#
        var fields: [String: String] = [:]
        for match in html.matches(of: pattern) {
            fields[unescape(String(match.1))] = unescape(String(match.2))
        }
        return fields
    }

    private static func unescape(_ text: String) -> String {
        text.replacingOccurrences(of: "&quot;", with: "\"")
            .replacingOccurrences(of: "&lt;", with: "<")
            .replacingOccurrences(of: "&gt;", with: ">")
            .replacingOccurrences(of: "&amp;", with: "&")
    }
}

/// The real `AuthenticationService`, the real SDK, and a server that is not.
///
/// What these prove is that the mock server is good enough to stand in for a real one from the
/// first keystroke to a `UserSession` — which is the whole of what it is for. If one of these
/// starts failing after an SDK update, the SDK has started asking for something the mock does not
/// answer, and `server.unanswered` names it.
@MainActor
@Suite("Sign-in mock server", .serialized)
struct SignInMockServerTests {
    /// Delay just the response under test. The next server can finish before the first
    /// one answers, without a timing assumption or any public network traffic.
    private struct HeldResponse: HTTPUpstream {
        let server = SignInMockServer(configuration: .init(serverName: "first.test", offersOAuth: false))
        let started = AsyncStream<Void>.makeStream()
        let resume = AsyncStream<Void>.makeStream()
        let holdLogin: Bool

        func send(_ request: ProxiedRequest) async throws -> ProxiedResponse {
            // The test supplies an explicit loopback URL and uses no discovery document.
            if request.target.hasPrefix("/.well-known/") { return ProxiedResponse(status: 404) }
            let response = try await server.send(request)
            let login = request.method == "POST" && request.target.contains("/login")
            if holdLogin ? login : request.target.contains("/versions") {
                started.continuation.finish()
                for await _ in resume.stream {}
            }
            return response
        }
    }

    private func service() -> AuthenticationService {
        AuthenticationService(environment: AppEnvironment(storage: .scratch(.temporaryDirectory.appending(component: "IskraMockTests-\(UUID())"))),
                              sessionStore: SessionStore(secrets: InMemorySecrets()))
    }

    @Test("a late server response cannot displace the newer sign-in", arguments: [false, true])
    func supersededSignIn(holdLogin: Bool) async throws {
        let root = URL.temporaryDirectory.appending(component: "IskraSignInRace-\(UUID())")
        defer { try? FileManager.default.removeItem(at: root) }
        let store = SessionStore(secrets: InMemorySecrets())
        let authentication = AuthenticationService(environment: .init(storage: .scratch(root)), sessionStore: store)
        let first = HeldResponse(holdLogin: holdLogin)
        let oldProxy = LocalHTTPProxy(upstream: first)
        let port = try await oldProxy.start()
        let oldAddress = "http://127.0.0.1:\(port)"
        defer {
            first.resume.continuation.finish()
            Task { await oldProxy.stop() }
        }
        let old = Task {
            _ = try await authentication.startSignIn(homeserverAddress: oldAddress)
            if holdLogin { _ = try await authentication.signIn(username: "alice", password: "password") }
        }
        try await withTimeout(.seconds(5)) {
            for await _ in first.started.stream {}
        }
        if holdLogin { await authentication.cancelSignIn() }
        let (newProxy, newAddress) = try await SignInMockServer().start()
        defer { Task { await newProxy.stop() } }
        _ = try await authentication.startSignIn(homeserverAddress: newAddress)
        first.resume.continuation.finish()
        do {
            try await old.value
            Issue.record("The superseded attempt finished")
        } catch AuthenticationError.noSignInInProgress {}
        #expect(try store.accounts().isEmpty)
        if holdLogin {
            #expect(first.server.requests.contains { $0.method == "POST" && $0.target.contains("/logout") })
        }
        let current = try await authentication.signIn(username: "alice", password: "password")
        #expect(current.userID == "@alice:iskra.test")
        #expect(try store.accounts().map(\.sessionID) == [current.sessionID])
    }

    @Test("discovery reports every way in that the server was told to offer")
    func discoversOptions() async throws {
        let server = SignInMockServer()
        let (proxy, address) = try await server.start()
        defer { Task { await proxy.stop() } }

        let options = try await service().startSignIn(homeserverAddress: address)

        #expect(options.supportsPassword)
        #expect(options.supportsOAuth)
        #expect(options.supportsRegistration)
    }

    @Test("a password-only server offers no registration")
    func passwordOnly() async throws {
        let server = SignInMockServer(configuration: .init(offersOAuth: false, offersRegistration: false))
        let (proxy, address) = try await server.start()
        defer { Task { await proxy.stop() } }

        let options = try await service().startSignIn(homeserverAddress: address)

        #expect(options.supportsPassword)
        #expect(!options.canUseSingleSignOn)
        #expect(!options.supportsRegistration)
    }

    @Test("the right password ends in a signed-in session")
    func signsInWithPassword() async throws {
        let server = SignInMockServer()
        let (proxy, address) = try await server.start()
        defer { Task { await proxy.stop() } }

        let authentication = service()
        _ = try await authentication.startSignIn(homeserverAddress: address)
        let session = try await authentication.signIn(username: "alice", password: "password")

        #expect(session.userID == "@alice:iskra.test")
    }

    @Test("the wrong password is refused")
    func refusesWrongPassword() async throws {
        let server = SignInMockServer()
        let (proxy, address) = try await server.start()
        defer { Task { await proxy.stop() } }

        let authentication = service()
        _ = try await authentication.startSignIn(homeserverAddress: address)

        await #expect(throws: AuthenticationError.self) {
            _ = try await authentication.signIn(username: "alice", password: "wrong")
        }
    }

    @Test("registering through the browser makes the account and signs into it")
    func registersThroughBrowser() async throws {
        let server = SignInMockServer()
        let (proxy, address) = try await server.start()
        defer { Task { await proxy.stop() } }

        let authentication = service()
        _ = try await authentication.startSignIn(homeserverAddress: address)
        let page = try await authentication.registrationURL()

        let answer = try await Browser().submit(page, username: "boris", password: "secret")
        let callback = try #require(answer.location, "the page should have redirected: \(answer.body)")
        #expect(callback.scheme == "wtf.iskra")

        let session = try await authentication.completeSingleSignOn(callbackURL: callback)

        #expect(session.userID == "@boris:iskra.test")
        #expect(server.accounts["boris"] == "secret")
    }

    @Test("registering a name that is taken stays on the page and says so")
    func registrationRefusesTakenName() async throws {
        let server = SignInMockServer()
        let (proxy, address) = try await server.start()
        defer { Task { await proxy.stop() } }

        let authentication = service()
        _ = try await authentication.startSignIn(homeserverAddress: address)
        let page = try await authentication.registrationURL()

        let answer = try await Browser().submit(page, username: "alice", password: "anything")

        #expect(answer.status == 200)
        #expect(answer.location == nil)
        #expect(answer.body.contains("занято"))
    }

    @Test("signing in through the browser works as well as by password")
    func signsInThroughBrowser() async throws {
        let server = SignInMockServer()
        let (proxy, address) = try await server.start()
        defer { Task { await proxy.stop() } }

        let authentication = service()
        _ = try await authentication.startSignIn(homeserverAddress: address)
        let page = try await authentication.singleSignOnURL()

        let answer = try await Browser().submit(page, username: "alice", password: "password")
        let callback = try #require(answer.location)
        let session = try await authentication.completeSingleSignOn(callbackURL: callback)

        #expect(session.userID == "@alice:iskra.test")
    }

    @Test("legacy SSO comes back with a login token and finishes the same way")
    func legacySingleSignOn() async throws {
        let server = SignInMockServer(configuration: .init(offersPassword: false, offersLegacySSO: true,
                                                         offersOAuth: false, offersRegistration: false))
        let (proxy, address) = try await server.start()
        defer { Task { await proxy.stop() } }

        let authentication = service()
        let options = try await authentication.startSignIn(homeserverAddress: address)
        #expect(options.supportsLegacySSO)
        #expect(!options.supportsOAuth)

        let page = try await authentication.singleSignOnURL()
        let answer = try await Browser().submit(page, username: "alice", password: "password")
        let callback = try #require(answer.location, "the page should have redirected: \(answer.body)")
        let session = try await authentication.completeSingleSignOn(callbackURL: callback)

        #expect(session.userID == "@alice:iskra.test")
    }
}
