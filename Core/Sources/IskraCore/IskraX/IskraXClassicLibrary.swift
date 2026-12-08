#if DEBUG || ISKRA_X_STANDALONE
import Darwin
import Foundation

/// Swift passes callbacks to the account SDK. Only Rust supplies the opaque identity argument.
final class IskraXClassicLibrary {
    typealias Open = @convention(c) (UnsafePointer<CChar>, UnsafePointer<UInt8>, UnsafePointer<UInt8>?,
                                     Int, UnsafeRawPointer?) -> UInt64
    typealias Request = @convention(c) (UInt64, UnsafePointer<UInt8>?, Int, UnsafeRawPointer?) -> UnsafeMutablePointer<CChar>?
    typealias BridgeOpen = @convention(c) (UInt64, UnsafePointer<CChar>, UnsafePointer<UInt8>,
                                           UnsafePointer<UInt8>?, Int, Open) -> UInt64
    typealias BridgeRequest = @convention(c) (UInt64, UInt64, UnsafePointer<UInt8>?,
                                              Int, Request) -> UnsafeMutablePointer<CChar>?

    let open: Open
    let request: Request
    let free: IskraXLibrary.Free
    let close: IskraXLibrary.Close
    private let handle: UnsafeMutableRawPointer

    init() throws {
        guard let directory = Bundle.main.privateFrameworksURL,
              let handle = dlopen(directory.appending(component: "libiskra_x_classic.dylib").path,
                                  RTLD_LOCAL | RTLD_NOW) else { throw IskraXFixtureClient.Failure.missingLibrary }
        guard let open = dlsym(handle, "iskra_x_classic_open_authorized"),
              let request = dlsym(handle, "iskra_x_classic_request_authorized"),
              let free = dlsym(handle, "iskra_x_classic_free"), let close = dlsym(handle, "iskra_x_classic_close") else {
            dlclose(handle)
            throw IskraXFixtureClient.Failure.missingLibrary
        }
        self.handle = handle
        self.open = unsafeBitCast(open, to: Open.self)
        self.request = unsafeBitCast(request, to: Request.self)
        self.free = unsafeBitCast(free, to: IskraXLibrary.Free.self)
        self.close = unsafeBitCast(close, to: IskraXLibrary.Close.self)
    }

    deinit { dlclose(handle) }
}

/// Access is serialized by the account lifecycle lock. Removing a scope closes its native
/// handles before the encrypted account directory and its master key are removed.
final class IskraXScopedSessions<Session>: @unchecked Sendable {
    private struct Entry {
        let scope: String
        let session: Session
        let close: (Session) -> Void
    }

    private var sessions: [UUID: Entry] = [:]

    func add(_ id: UUID, scope: String, session: Session, close: @escaping (Session) -> Void) {
        sessions[id] = Entry(scope: scope, session: session, close: close)
    }

    func get(_ id: UUID) -> Session? { sessions[id]?.session }

    func close(_ id: UUID) {
        if let entry = sessions.removeValue(forKey: id) { entry.close(entry.session) }
    }

    func close(scope: String) {
        let matches = sessions.keys.filter { sessions[$0]?.scope == scope }
        for id in matches { close(id) }
    }
}
#endif
