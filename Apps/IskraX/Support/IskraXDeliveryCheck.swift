#if ISKRA_X_STANDALONE && os(iOS) && !targetEnvironment(simulator)
import Foundation

/// Checks the installed account's setup without publishing messages,
/// changing settings, or logging conversation or contact identifiers.
enum IskraXDeliveryCheck {
    static var requested: Bool { CommandLine.arguments.contains("--verify-iskra-x-delivery") }

    @MainActor static func run() async -> Never {
        do {
            let account = try IskraXAccountClient()
            try await account.open()
            let list = try await IskraXAccountsWire.send("list", to: account)
            if list["selected"] as? String == nil {
                log("no selected account")
                exit(0)
            }
            try await account.openGroupWorkspace()
            let setup = try await IskraXGroupWire.send(.init(command: "delivery_settings"), via: account)
            let state = try await IskraXGroupWire.send(.init(command: "list"), via: account)
            let routes = setup.routes?.count ?? (setup.route == nil ? 0 : 1)
            let activeRooms = state.rooms?.filter { $0.status == .active } ?? []
            log("relays=\(routes) verified_contacts=\(setup.contacts?.count ?? 0) active_chats=\(activeRooms.count) awaiting_invitation=\(activeRooms.filter(\.needsDirectInvitation).count)")
            await account.closeGroupWorkspace()
            exit(0)
        } catch {
            log("account or workspace unavailable")
            exit(1)
        }
    }

    private static func log(_ status: String) {
        FileHandle.standardOutput.write(Data("Iskra X delivery: \(status)\n".utf8))
    }
}
#endif
