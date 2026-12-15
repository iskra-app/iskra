import Foundation
import Observation
import IskraCore

/// Pick the intent before looking up the server. A browser returning to the app must never
/// start registration again, so only an explicit submission of the address can launch it.
@MainActor
@Observable
public final class SignInModel {
    public enum Intent: Equatable { case signIn, createAccount }
    public enum Step: Equatable {
        case welcome
        case enteringAddress(Intent)
        case methods(SignInOptions)
        case credentials(SignInOptions, Intent)
    }

    public private(set) var step: Step = .welcome
    public var address: String = "" {
        didSet {
            if oldValue != address {
                problem = nil
            }
        }
    }
    public var registrationCode = ""
    public private(set) var needsCode = false
    public private(set) var isBusy = false
    /// Always a sentence, always about what the user should do next.
    public private(set) var problem: LocalizedStringResource?

    var bridgeEnabled: Bool { TunnelSettings.asksForBridge() }

    public var username: String = ""
    public var password: String = ""

    let authentication: AuthenticationService
    private let onSignedIn: @MainActor (UserSession) -> Void

    public init(authentication: AuthenticationService = AuthenticationService(),
                address: String = "",
                onSignedIn: @escaping @MainActor (UserSession) -> Void) {
        self.authentication = authentication
        self.address = address
        self.onSignedIn = onSignedIn
    }

    public var canContinue: Bool {
        guard case .enteringAddress = step else { return false }
        return !address.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && !isBusy
    }

    public var canSubmit: Bool {
        !isBusy && !username.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && !password.isEmpty
            && (!needsCode || !registrationCode.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
    }

    /// Keep the typed ID in the address field, but show and look up only its server.
    private var accountAddress: (name: String, server: String) {
        let typed = address.trimmingCharacters(in: .whitespacesAndNewlines)
        if typed.hasPrefix("@"), let colon = typed.firstIndex(of: ":") {
            return (String(typed[..<colon].dropFirst()), String(typed[typed.index(after: colon)...]))
        }
        return ("", typed)
    }

    public var serverName: String {
        var name = accountAddress.server
        for prefix in ["https://", "http://"] where name.lowercased().hasPrefix(prefix) {
            name.removeFirst(prefix.count)
        }
        while name.hasSuffix("/") { name.removeLast() }
        return name
    }

    public func begin(_ intent: Intent) {
        guard step == .welcome, !isBusy else { return }
        step = .enteringAddress(intent)
    }

    public func findServer() async {
        guard case let .enteringAddress(intent) = step, canContinue else { return }
        let account = accountAddress
        if address.trimmingCharacters(in: .whitespacesAndNewlines).hasPrefix("@"),
           intent == .createAccount || account.name.isEmpty || account.server.isEmpty {
            problem = Strings.SignIn.Problem.notFound
            return
        }
        guard let options = await lookUp(account.server) else { return }
        switch intent {
        case .signIn:
            username = account.name
            if options.canUseSingleSignOn && !bridgeEnabled {
                step = .methods(options)
            } else if options.supportsPassword {
                step = .credentials(options, .signIn)
            } else {
                problem = Strings.SignIn.Problem.browserNeedsDirect
            }
        case .createAccount:
            if options.supportsOAuth && options.supportsRegistration {
                await inBrowser(registering: true) { try await self.authentication.registrationURL() }
            } else if options.canTryPasswordRegistration {
                step = .credentials(options, .createAccount)
            } else {
                problem = Strings.SignIn.Problem.noRegistration
            }
        }
    }

    public func usePassword() {
        guard !isBusy, case let .methods(options) = step, options.supportsPassword else { return }
        problem = nil
        step = .credentials(options, .signIn)
    }

    /// Within one server we can reuse the attempt. Returning to the address closes it.
    public func back() async {
        guard !isBusy else { return }
        clearForm()
        problem = nil
        switch step {
        case .welcome: return
        case .enteringAddress:
            step = .welcome
        case .methods:
            step = .enteringAddress(.signIn)
        case let .credentials(options, intent):
            if intent == .signIn && options.canUseSingleSignOn && !bridgeEnabled {
                username = accountAddress.name
                step = .methods(options)
                return
            }
            step = .enteringAddress(intent)
        }
        isBusy = true
        await authentication.cancelSignIn()
        isBusy = false
    }

    private func clearForm() {
        username = ""
        password = ""
        registrationCode = ""
        needsCode = false
    }

    private func lookUp(_ server: String) async -> SignInOptions? {
        isBusy = true
        problem = nil
        defer { isBusy = false }

        do {
            return try await authentication.startSignIn(homeserverAddress: server)
        } catch AuthenticationError.homeserverNotFound {
            problem = Strings.SignIn.Problem.notFound
        } catch AuthenticationError.homeserverUnreachable {
            problem = Strings.SignIn.Problem.unreachable
        } catch AuthenticationError.noSupportedSignInMethod {
            problem = Strings.SignIn.Problem.unsupportedMethod
        } catch AuthenticationError.storageUnavailable {
            // Nothing to do with what they typed, so do not send them back to the
            // address field to hunt for a typo that isn't there.
            problem = Strings.SignIn.Problem.storageUnavailable
        } catch AuthenticationError.bridgeRefused(let refusal) {
            // The same reasoning: the address is fine, the bridge will not go there. The SDK would
            // have called it "not found" and sent them hunting for a typo.
            problem = Strings.Bridge.refusal(refusal)
        } catch AuthenticationError.bridgeUnavailable {
            problem = Strings.SignIn.Problem.bridgeUnavailable
        } catch {
            problem = Strings.SignIn.Problem.unreachable
        }
        return nil
    }

    /// Opens the browser for single sign-on and waits for it to come back.
    public func continueWithSingleSignOn() async {
        guard !isBusy, case .methods = step else { return }
        await inBrowser(registering: false) { try await self.authentication.singleSignOnURL() }
    }

    private func inBrowser(registering: Bool, _ address: @escaping () async throws -> URL) async {
        let incomplete = registering ? Strings.SignIn.Problem.registrationIncomplete : Strings.SignIn.Problem.ssoIncomplete
        guard !TunnelSettings.asksForBridge() else {
            problem = Strings.SignIn.Problem.browserNeedsDirect
            return
        }
        isBusy = true
        problem = nil
        defer { isBusy = false }

        let url: URL
        do {
            url = try await address()
        } catch AccountActionFailure.browserNeedsDirect {
            problem = Strings.SignIn.Problem.browserNeedsDirect
            return
        } catch {
            Log.session.error("could not work out where to send the browser: \(Log.describe(error), privacy: .public)")
            problem = incomplete
            return
        }

        let callback: URL
        do {
            let scheme = URL(string: AppEnvironment.default.oauthRedirectURI)?.scheme
            callback = try await WebAuthentication.run(url: url, callbackScheme: scheme)
        } catch AccountActionFailure.browserNeedsDirect {
            problem = Strings.SignIn.Problem.browserNeedsDirect
            return
        } catch is CancellationError {
            // The user closed the browser. Not an error, and not worth a message.
            return
        } catch {
            // The error, not the URL: a callback URL carries the authorization code.
            Log.session.error("the browser did not come back: \(Log.describe(error), privacy: .public)")
            problem = incomplete
            return
        }

        do {
            let session = try await authentication.completeSingleSignOn(callbackURL: callback)
            finish(with: session)
        } catch AuthenticationError.alreadySignedIn {
            alreadyOnTheDevice()
        } catch {
            Log.session.error("the server would not finish the sign-in: \(Log.describe(error), privacy: .public)")
            problem = incomplete
        }
    }

    public func submitCredentials() async {
        guard case let .credentials(options, intent) = step, canSubmit else { return }
        isBusy = true
        problem = nil
        defer {
            isBusy = false
            password = ""
            registrationCode = ""
        }

        var name = username.trimmingCharacters(in: .whitespacesAndNewlines)
        if intent == .createAccount {
            do {
                name = try await authentication.registerWithPassword(
                    username: name, password: password,
                    code: registrationCode.trimmingCharacters(in: .whitespacesAndNewlines)
                )
            } catch let failure as RegistrationError {
                switch failure {
                case .closed, .unsupportedCheck:
                    clearForm()
                    step = .enteringAddress(.createAccount)
                    problem = failure == .closed ? Strings.SignIn.Problem.registrationClosed : Strings.SignIn.Problem.registrationCheck
                case .codeRequired, .invalidCode:
                    needsCode = true
                    problem = failure == .codeRequired ? Strings.SignIn.Problem.codeRequired : Strings.SignIn.Problem.invalidCode
                case .nameTaken: problem = Strings.SignIn.Problem.nameTaken
                case .rejected: problem = Strings.SignIn.Problem.registrationRejected
                case .incomplete: problem = Strings.SignIn.Problem.registrationIncomplete
                }
                return
            } catch {
                problem = Strings.SignIn.Problem.unreachable
                return
            }
        }

        do {
            let session = try await authentication.signIn(username: name, password: password)
            clearForm()
            finish(with: session)
        } catch AuthenticationError.alreadySignedIn {
            alreadyOnTheDevice()
        } catch {
            if intent == .createAccount {
                // A second submission must log in, never try to create the account again.
                step = .credentials(options, .signIn)
                needsCode = false
                username = name
                problem = Strings.SignIn.Problem.accountCreated
            } else {
                problem = Strings.SignIn.Problem.badCredentials
            }
        }
    }

    private func alreadyOnTheDevice() {
        step = .enteringAddress(.signIn)
        clearForm()
        problem = Strings.SignIn.Problem.alreadySignedIn
    }

    private func finish(with session: UserSession) {
        isBusy = false
        onSignedIn(session)
    }
}
