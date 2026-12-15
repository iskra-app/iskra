import Foundation

/// Registration is a separate capability from password login. Only /register can tell us
/// which checks apply to this name. Never probe it until the user actually submits the form.
public enum RegistrationError: Error, Equatable {
    case closed, unsupportedCheck, codeRequired, invalidCode, nameTaken, rejected, incomplete
}

enum PasswordRegistration {
    private static let dummy = "m.login.dummy"
    private static let invitation = "m.login.registration_token"

    /// The FFI has no /register. Ask for no device or tokens, then let the SDK do the
    /// ordinary login with the ID the server assigned (which can differ from the input).
    static func register(username: String, password: String, code: String,
                         isolation: isolated (any Actor)? = #isolation,
                         send: (ProxiedRequest) async throws -> ProxiedResponse) async throws -> String {
        var body: [String: Any] = ["username": username, "password": password, "inhibit_login": true]
        var attempted = Set<String>()
        // Each stage may run once. Never accept terms, a CAPTCHA or an unknown check for the user.
        while true {
            let response = try await send(ProxiedRequest(
                method: "POST", target: "/_matrix/client/v3/register",
                headers: ["Content-Type": "application/json"], body: try JSONSerialization.data(withJSONObject: body)
            ))
            let result = (try? JSONSerialization.jsonObject(with: response.body) as? [String: Any]) ?? [:]
            if response.status == 200, let id = result["user_id"] as? String, id.hasPrefix("@"), id.contains(":") {
                return id
            }
            switch result["errcode"] as? String {
            case "M_USER_IN_USE": throw RegistrationError.nameTaken
            case "M_INVALID_USERNAME", "M_EXCLUSIVE", "M_WEAK_PASSWORD": throw RegistrationError.rejected
            default: break
            }
            if attempted.contains(invitation), [401, 403].contains(response.status), result["errcode"] != nil {
                throw RegistrationError.invalidCode
            }
            switch response.status {
            case 403, 404, 405: throw RegistrationError.closed
            case 400: throw RegistrationError.rejected
            case 401: break
            default: throw RegistrationError.incomplete
            }

            guard let flows = result["flows"] as? [[String: Any]],
                  let session = result["session"] as? String, !session.isEmpty else {
                throw RegistrationError.unsupportedCheck
            }
            let completed = Set(result["completed"] as? [String] ?? [])
            let choices = flows.compactMap { $0["stages"] as? [String] }
                .map { $0.filter { !completed.contains($0) } }
                .filter { !$0.isEmpty && $0.allSatisfy { $0 == dummy || $0 == invitation } }
            guard let stage = (choices.first { !$0.contains(invitation) } ?? choices.first)?.first else {
                throw RegistrationError.unsupportedCheck
            }
            guard attempted.insert(stage).inserted else {
                throw stage == invitation ? RegistrationError.invalidCode : RegistrationError.incomplete
            }
            var auth = ["type": stage, "session": session]
            if stage == invitation {
                guard !code.isEmpty else { throw RegistrationError.codeRequired }
                auth["token"] = code
            }
            body["auth"] = auth
        }
    }
}
