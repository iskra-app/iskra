import Foundation
import Testing

@testable import IskraCore

struct PasswordRegistrationTests {
    private func challenge(_ stages: [String], completed: [String] = []) throws -> ProxiedResponse {
        let data = try JSONSerialization.data(withJSONObject: [
            "session": "first", "flows": [["stages": stages]], "completed": completed
        ])
        return ProxiedResponse(status: 401, body: data)
    }

    @Test func invitationThenDummy() async throws {
        let invite = "m.login.registration_token"
        let dummy = "m.login.dummy"
        var calls = 0
        let name = try await PasswordRegistration.register(username: "anna", password: "pass", code: "code") { request in
            calls += 1
            #expect(request.method == "POST")
            #expect(request.target == "/_matrix/client/v3/register")
            let json = try #require(JSONSerialization.jsonObject(with: request.body) as? [String: Any])
            #expect(json["inhibit_login"] as? Bool == true)
            let auth = json["auth"] as? [String: String]
            switch calls {
            case 1:
                #expect(auth == nil)
                return try challenge([invite, dummy])
            case 2:
                #expect(auth == ["type": invite, "session": "first", "token": "code"])
                return try challenge([invite, dummy], completed: [invite])
            default:
                #expect(auth == ["type": dummy, "session": "first"])
                return ProxiedResponse(status: 200, body: Data(#"{"user_id":"@anna:example.org"}"#.utf8))
            }
        }
        #expect(name == "@anna:example.org")
        #expect(calls == 3)
    }

    @Test func requestsCodeOnlyWhenNeeded() async {
        await #expect(throws: RegistrationError.codeRequired) {
            _ = try await PasswordRegistration.register(username: "anna", password: "pass", code: "") { _ in
                try challenge(["m.login.registration_token"])
            }
        }
    }

    @Test func refusesUnsupportedChecksBeforeStarting() async {
        var calls = 0
        await #expect(throws: RegistrationError.unsupportedCheck) {
            _ = try await PasswordRegistration.register(username: "anna", password: "pass", code: "") { _ in
                calls += 1
                return try challenge(["m.login.dummy", "m.login.terms"])
            }
        }
        #expect(calls == 1)
    }

    @Test func doesNotResubmitTheSameInvitation() async {
        var calls = 0
        await #expect(throws: RegistrationError.invalidCode) {
            _ = try await PasswordRegistration.register(username: "anna", password: "pass", code: "invalid") { _ in
                calls += 1
                return try challenge(["m.login.registration_token"])
            }
        }
        #expect(calls == 2)
    }
}
