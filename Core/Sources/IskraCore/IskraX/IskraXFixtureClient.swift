#if DEBUG || ISKRA_X_STANDALONE
import Darwin
import Foundation
import Security

/// The fixture uses an optional library embedded in the signed debug app bundle.
/// The Matrix app and its extensions need no Rust fixture artifact to build or launch.
public actor IskraXFixtureClient {
    public enum Failure: Error {
        case missingLibrary
        case invalidKey
        case storage
        case invalidResponse
        case refused(String)
    }

    #if DEBUG
    public struct Command: Encodable, Sendable {
        let command: String
        var room: String?
        var operation: String?
        var text: String?
        var offline: Bool?

        public static func tick(room: String?) -> Self { .init(command: "tick", room: room) }
        public static func send(room: String, operation: String, text: String) -> Self {
            .init(command: "send", room: room, operation: operation, text: text)
        }
        public static func retry(_ operation: String) -> Self { .init(command: "retry", operation: operation) }
        public static func offline(_ value: Bool) -> Self { .init(command: "set_offline", offline: value) }
    }

    public struct Reply: Decodable, Sendable {
        public struct Room: Decodable, Sendable, Identifiable {
            public let id: String
            public let name: String
            public let lastMessage: OtherMessage?
        }

        public struct OtherMessage: Decodable, Sendable, Identifiable {
            public enum Delivery: String, Decodable, Sendable { case incoming, queued, sent, failed }
            public let id: String
            public let text: String
            public let timestampMs: Int64
            public let delivery: Delivery
        }

        public let result: String
        public let version: UInt32
        public let rooms: [Room]?
        public let messages: [OtherMessage]?
        public let offline: Bool?
        public let error: String?
    }

    private let library: IskraXLibrary
    private var id: UInt64 = 0

    public init() throws {
        library = try IskraXLibrary(scope: "fixture")
    }

    public func open() throws {
        guard id == 0 else { return }
        id = try library.openStore(directory: "Iskra-X-Fixture", filename: "fixture.sqlite3",
                                   keychain: AppEnvironment.iskraXFixtureKeychain, keyName: "storage-v1")
    }

    public func request(_ command: Command) throws -> Reply {
        try Task.checkCancellation()
        guard id != 0 else { throw Failure.storage }
        let request = try JSONEncoder().encode(command)
        let output = request.withUnsafeBytes { buffer in
            library.request(id, buffer.bindMemory(to: UInt8.self).baseAddress, buffer.count)
        }
        guard let output else { throw Failure.invalidResponse }
        defer { library.free(output) }
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        let reply = try decoder.decode(Reply.self, from: Data(bytes: output, count: strlen(output)))
        guard reply.version == 1 else { throw Failure.invalidResponse }
        if let error = reply.error { throw Failure.refused(error) }
        return reply
    }

    public func close() {
        guard id != 0 else { return }
        library.close(id)
        id = 0
    }

    deinit { if id != 0 { library.close(id) } }
    #endif
}

/// The handle and symbols are immutable and stay alive for calls made by the owning actor.
final class IskraXLibrary: @unchecked Sendable {
    typealias Open = @convention(c) (UnsafePointer<CChar>, UnsafePointer<UInt8>) -> UInt64
    typealias Request = @convention(c) (UInt64, UnsafePointer<UInt8>?, Int) -> UnsafeMutablePointer<CChar>?
    typealias Free = @convention(c) (UnsafeMutablePointer<CChar>) -> Void
    typealias Close = @convention(c) (UInt64) -> Void
    typealias Invalidate = @convention(c) () -> UInt8
    typealias Recovered = @convention(c) (UInt64) -> UInt8
    typealias EmergencyPIN = @convention(c) (UnsafePointer<UInt8>?, Int, UnsafePointer<UInt8>?,
                                            UnsafeMutablePointer<UInt8>?, UInt8) -> UInt8

    private let handle: UnsafeMutableRawPointer
    let open: Open
    let request: Request
    let free: Free
    let close: Close
    let recoveryOpen: Open?
    let invalidate: Invalidate?
    let recovered: Recovered?
    let emergencyPIN: EmergencyPIN?

    func symbol(_ name: String) -> UnsafeMutableRawPointer? { dlsym(handle, name) }

    init(scope: String) throws {
        guard let frameworks = Bundle.main.privateFrameworksURL else {
            throw IskraXFixtureClient.Failure.missingLibrary
        }
        let url = frameworks.appending(component: "libiskra_x_sdk.dylib")
        guard let handle = dlopen(url.path, RTLD_LOCAL | RTLD_NOW) else {
            throw IskraXFixtureClient.Failure.missingLibrary
        }
        guard let open = dlsym(handle, "iskra_x_\(scope)_open"),
              let request = dlsym(handle, "iskra_x_\(scope)_request"),
              let free = dlsym(handle, "iskra_x_\(scope)_free"),
              let close = dlsym(handle, "iskra_x_\(scope)_close") else {
            dlclose(handle)
            throw IskraXFixtureClient.Failure.missingLibrary
        }
        self.handle = handle
        self.open = unsafeBitCast(open, to: Open.self)
        self.request = unsafeBitCast(request, to: Request.self)
        self.free = unsafeBitCast(free, to: Free.self)
        self.close = unsafeBitCast(close, to: Close.self)
        recoveryOpen = dlsym(handle, "iskra_x_\(scope)_open_recovery").map { unsafeBitCast($0, to: Open.self) }
        invalidate = dlsym(handle, "iskra_x_\(scope)_invalidate").map { unsafeBitCast($0, to: Invalidate.self) }
        recovered = dlsym(handle, "iskra_x_\(scope)_recovered").map { unsafeBitCast($0, to: Recovered.self) }
        emergencyPIN = dlsym(handle, "iskra_x_\(scope)_pin").map { unsafeBitCast($0, to: EmergencyPIN.self) }
    }

    func openStore(directory: String, filename: String, keychain: Keychain, keyName: String,
                   recoveryOnly: Bool = false) throws -> UInt64 {
        typealias Failure = IskraXFixtureClient.Failure
        let folder = URL.applicationSupportDirectory.appending(component: directory, directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true,
                                                 attributes: [.posixPermissions: 0o700])
        var excludedFolder = folder
        var resource = URLResourceValues()
        resource.isExcludedFromBackup = true
        try excludedFolder.setResourceValues(resource)
        let database = folder.appending(component: filename)
        var key = Data()
        defer { key.resetBytes(in: 0..<key.count) }
        if let existing = try keychain.data(for: keyName) {
            key = existing
        } else {
            guard !FileManager.default.fileExists(atPath: database.path) else { throw Failure.invalidKey }
            key = Data(count: 32)
            let result = key.withUnsafeMutableBytes { bytes in
                SecRandomCopyBytes(kSecRandomDefault, bytes.count, bytes.baseAddress!)
            }
            guard result == errSecSuccess else { throw Failure.invalidKey }
            if try !keychain.insertIfMissing(key, for: keyName) {
                guard let existing = try keychain.data(for: keyName) else { throw Failure.invalidKey }
                key.resetBytes(in: 0..<key.count)
                key = existing
            }
        }
        guard key.count == 32 else { throw Failure.invalidKey }
        guard let storeOpen = recoveryOnly ? recoveryOpen : open else { throw Failure.missingLibrary }
        let id = database.path.withCString { path in
            key.withUnsafeBytes { bytes in storeOpen(path, bytes.bindMemory(to: UInt8.self).baseAddress!) }
        }
        guard id != 0 else { throw Failure.storage }
        return id
    }

    deinit { dlclose(handle) }
}
#endif
