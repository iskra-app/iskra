import Testing
import MatrixRustSDK
@testable import IskraCore

struct ResetApprovalTests {
    @Test func passwordAndBrowserApprovalUseTheirOwnChallenge() throws {
        let password = CrossSigningResetAuthType.uiaa(info: .init(session: "password-challenge"))
        let browser = CrossSigningResetAuthType.oAuth(
            info: .init(approvalUrl: "https://example.invalid/approve", session: "browser-challenge"))
        let user = "@alice:example.invalid"
        let proof = try password.resetApproval(password: "fixture", userID: user)
        #expect(proof == .password(passwordDetails: .init(identifier: user, password: "fixture",
                                                          session: "password-challenge")))
        #expect(try browser.resetApproval(password: nil, userID: user) == .oAuth(session: "browser-challenge"))
        #expect(throws: AccountActionFailure.startOver) {
            try password.resetApproval(password: nil, userID: user)
        }
        #expect(throws: AccountActionFailure.startOver) {
            try browser.resetApproval(password: "fixture", userID: user)
        }
    }

    @Test func missingChallengeIsRefused() {
        let empty = CrossSigningResetAuthType.uiaa(info: .init(session: ""))
        #expect(throws: AccountActionFailure.startOver) {
            try empty.resetApproval(password: "fixture", userID: "@alice:example.invalid")
        }
    }
}
